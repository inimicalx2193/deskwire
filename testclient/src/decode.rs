//! Software H.264 decoding through Media Foundation, to BGRA.

use deskwire_core::{
    h264::repackage,
    wire::{bad, Result},
};
use std::mem::ManuallyDrop;
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};

type Win<T> = windows::core::Result<T>;

pub struct Decoder {
    mft: IMFTransform,
    w: usize,
    h: usize,
    time: i64,
}

impl Decoder {
    pub fn new(w: usize, h: usize) -> Win<Self> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            mft.cast_low_latency();
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
            mft.SetInputType(0, &t, 0)?;
            pick_nv12(&mft)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, w, h, time: 0 })
        }
    }

    /// Decodes packets in order and returns the last picture, if any.
    pub fn decode(&mut self, packets: &[Vec<u8>]) -> Result<Option<Vec<u8>>> {
        let mut last = None;
        for p in packets {
            if let Some(v) = unsafe { self.one(&as_mac_sees_it(p)) }.map_err(std::io::Error::other)? {
                last = Some(v);
            }
        }
        last.map(|v| self.to_bgra(&v)).transpose()
    }

    unsafe fn one(&mut self, p: &[u8]) -> Win<Option<Vec<u8>>> {
        let b = MFCreateMemoryBuffer(p.len() as u32)?;
        let mut d = std::ptr::null_mut();
        b.Lock(&mut d, None, None)?;
        std::ptr::copy_nonoverlapping(p.as_ptr(), d, p.len());
        b.Unlock()?;
        b.SetCurrentLength(p.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        self.time += 1;
        s.SetSampleTime(self.time * 166_667)?;
        self.mft.ProcessInput(0, &s, 0)?;

        let mut last = None;
        loop {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(self.mft.GetOutputStreamInfo(0)?.cbSize)?)?;
            let mut o = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(s)), ..Default::default() }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut o, &mut status);
            let s = ManuallyDrop::take(&mut o[0].pSample);
            ManuallyDrop::drop(&mut o[0].pEvents);
            match r {
                Ok(()) => {
                    let b = s.unwrap().ConvertToContiguousBuffer()?;
                    let (mut d, mut n) = (std::ptr::null_mut(), 0);
                    b.Lock(&mut d, None, Some(&mut n))?;
                    last = Some(std::slice::from_raw_parts(d, n as usize).to_vec());
                    b.Unlock()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => pick_nv12(&self.mft)?,
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(last),
                Err(e) => return Err(e),
            }
        }
    }

    /// BT.709 limited range to full-range BGRA.
    fn to_bgra(&self, v: &[u8]) -> Result<Vec<u8>> {
        let (w, h) = (self.w, self.h);
        // The decoder pads the height to whole 16-pixel blocks.
        let rows = v.len() * 2 / 3 / w;
        if rows < h {
            return Err(bad("decoded picture is too small"));
        }
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let luma = &v[y * w..][..w];
            let chroma = &v[(rows + y / 2) * w..][..w];
            for x in 0..w {
                let l = (luma[x] as i32 - 16) * 298;
                let (u, r) = (chroma[x & !1] as i32 - 128, chroma[x | 1] as i32 - 128);
                let c = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
                out.extend([c(l + 541 * u), c(l - 55 * u - 136 * r), c(l + 459 * r), 255]);
            }
        }
        Ok(out)
    }
}

/// Repackages a packet for Apple's decoder and back again, so every test run
/// also checks the step that the Mac client depends on.
fn as_mac_sees_it(p: &[u8]) -> Vec<u8> {
    let p = repackage(p);
    let mut out = Vec::new();
    for set in [&p.sps, &p.pps].into_iter().flatten() {
        out.extend([0, 0, 0, 1]);
        out.extend(set);
    }
    let mut rest = &p.data[..];
    while let Some((n, tail)) = rest.split_first_chunk::<4>() {
        let (unit, tail) = tail.split_at(u32::from_be_bytes(*n) as usize);
        out.extend([0, 0, 0, 1]);
        out.extend(unit);
        rest = tail;
    }
    out
}

unsafe fn pick_nv12(mft: &IMFTransform) -> Win<()> {
    let mut i = 0;
    loop {
        let t = mft.GetOutputAvailableType(0, i)?;
        if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
            return mft.SetOutputType(0, &t, 0);
        }
        i += 1;
    }
}

trait LowLatency {
    unsafe fn cast_low_latency(&self);
}

impl LowLatency for IMFTransform {
    unsafe fn cast_low_latency(&self) {
        use windows::core::Interface;
        // The software decoder reads this as an attribute.
        if let Ok(a) = self.GetAttributes() {
            let _ = a.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
        }
        if let Ok(a) = self.cast::<ICodecAPI>() {
            let _ = a.SetValue(&CODECAPI_AVLowLatencyMode, &true.into());
        }
    }
}
