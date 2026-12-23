//! Hardware H.264 decoding through VideoToolbox, to BGRA.

use deskwire_core::{
    h264::repackage,
    wire::{bad, Result},
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_video_toolbox::*;
use std::{
    ffi::c_void,
    ptr::{null, null_mut, NonNull},
};

const BGRA: i32 = 0x4247_5241; // 'BGRA'

/// Filled in by the decoder callback.
struct Output {
    w: usize,
    h: usize,
    px: Option<Vec<u8>>,
}

pub struct Decoder {
    /// Boxed so its address stays put for the callback.
    out: Box<Output>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    session: Option<(CFRetained<VTDecompressionSession>, CFRetained<CMFormatDescription>)>,
}

fn check(what: &str, status: i32) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(bad(&format!("{what} failed ({status})"))) }
}

/// Takes ownership of an object returned through a pointer.
unsafe fn owned<T: objc2_core_foundation::Type>(p: *const T, what: &str) -> Result<CFRetained<T>> {
    let p = NonNull::new(p as *mut T).ok_or_else(|| bad(&format!("{what} returned nothing")))?;
    Ok(CFRetained::from_raw(p))
}

unsafe extern "C-unwind" fn decoded(
    out: *mut c_void,
    _: *mut c_void,
    status: i32,
    _: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _: CMTime,
    _: CMTime,
) {
    let out = &mut *(out as *mut Output);
    let Some(image) = image.as_ref().filter(|_| status == 0) else { return };
    if CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly) != 0 {
        return;
    }
    let base = CVPixelBufferGetBaseAddress(image) as *const u8;
    let stride = CVPixelBufferGetBytesPerRow(image);
    let big_enough = CVPixelBufferGetWidth(image) >= out.w && CVPixelBufferGetHeight(image) >= out.h;
    if !base.is_null() && big_enough && stride >= out.w * 4 {
        let mut px = Vec::with_capacity(out.w * out.h * 4);
        for y in 0..out.h {
            px.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), out.w * 4));
        }
        out.px = Some(px);
    }
    CVPixelBufferUnlockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly);
}

impl Decoder {
    pub fn new(w: usize, h: usize) -> Self {
        Self { out: Box::new(Output { w, h, px: None }), sps: Vec::new(), pps: Vec::new(), session: None }
    }

    /// Decodes packets in order and returns the last picture, if any.
    pub fn decode(&mut self, packets: &[Vec<u8>]) -> Result<Option<Vec<u8>>> {
        self.out.px = None;
        for p in packets {
            let p = repackage(p);
            let (sps, pps) = (p.sps.unwrap_or_else(|| self.sps.clone()), p.pps.unwrap_or_else(|| self.pps.clone()));
            if sps != self.sps || pps != self.pps {
                self.close();
                (self.sps, self.pps) = (sps, pps);
            }
            if self.session.is_none() {
                self.session = Some(unsafe { self.open()? });
            }
            if !p.data.is_empty() {
                unsafe { self.one(&p.data)? };
            }
        }
        Ok(self.out.px.take())
    }

    unsafe fn open(&mut self) -> Result<(CFRetained<VTDecompressionSession>, CFRetained<CMFormatDescription>)> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err(bad("video started without its settings"));
        }
        let sets = [NonNull::from(&self.sps[0]), NonNull::from(&self.pps[0])];
        let sizes = [self.sps.len(), self.pps.len()];
        let mut format: *const CMFormatDescription = null();
        check("reading the video format", CMVideoFormatDescriptionCreateFromH264ParameterSets(
            None,
            2,
            NonNull::from(&sets[0]),
            NonNull::from(&sizes[0]),
            4,
            NonNull::from(&mut format),
        ))?;
        let format = owned(format, "the video format")?;

        let bgra = CFNumber::new_i32(BGRA);
        let keys: [&CFString; 1] = [kCVPixelBufferPixelFormatTypeKey];
        let values: [&CFType; 1] = [&bgra];
        let want = CFDictionary::from_slices(&keys, &values);
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(decoded),
            decompressionOutputRefCon: &mut *self.out as *mut Output as *mut c_void,
        };
        let mut session: *mut VTDecompressionSession = null_mut();
        check("starting the video decoder", VTDecompressionSession::create(
            None,
            &format,
            None,
            Some(want.as_opaque()),
            &callback,
            NonNull::from(&mut session),
        ))?;
        Ok((owned(session, "the video decoder")?, format))
    }

    unsafe fn one(&mut self, data: &[u8]) -> Result<()> {
        let Some((session, format)) = &self.session else { return Ok(()) };
        let mut block: *mut CMBlockBuffer = null_mut();
        check("making a video buffer", CMBlockBuffer::create_with_memory_block(
            None,
            null_mut(),
            data.len(),
            None,
            null(),
            0,
            data.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        ))?;
        let block = owned(block, "the video buffer")?;
        check("filling a video buffer", CMBlockBuffer::replace_data_bytes(NonNull::from(&data[0]).cast(), &block, 0, data.len()))?;

        let size = data.len();
        let mut sample: *mut CMSampleBuffer = null_mut();
        check("wrapping a video frame", CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(format),
            1,
            0,
            null(),
            1,
            &size,
            NonNull::from(&mut sample),
        ))?;
        let sample = owned(sample, "the video frame")?;
        // With no flags, the callback has run by the time this returns.
        check("decoding video", session.decode_frame(&sample, VTDecodeFrameFlags(0), null_mut(), null_mut()))
    }

    fn close(&mut self) {
        if let Some((s, _)) = self.session.take() {
            unsafe { s.invalidate() };
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.close();
    }
}
