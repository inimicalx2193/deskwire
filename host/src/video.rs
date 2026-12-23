//! Hardware H.264 encoding through Media Foundation.

#![allow(non_upper_case_globals)] // Windows constant names

use crate::capture::{texture, Capture};
use std::{
    mem::ManuallyDrop,
    time::{Duration, Instant},
};
use windows::{
    core::{Error, Interface, Result, GUID, VARIANT},
    Win32::{
        Foundation::E_FAIL,
        Graphics::{
            Direct3D11::*,
            Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL},
        },
        Media::MediaFoundation::*,
        System::Com::CoTaskMemFree,
    },
};

const FPS: u32 = 60;
/// The encoder may still be reading earlier frames, so inputs rotate.
const POOL: usize = 6;
/// Longest wait for a frame before carrying on without it.
const PATIENCE: Duration = Duration::from_millis(60);

/// Converts BGRA to NV12 on the GPU, as BT.709 limited range.
struct Converter {
    ctx: ID3D11VideoContext,
    proc: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    pool: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Converter {
    unsafe fn new(cap: &Capture) -> Result<Self> {
        let (w, h) = (cap.w as u32, cap.h as u32);
        let dev: ID3D11VideoDevice = cap.dev.cast()?;
        let ctx: ID3D11VideoContext = cap.ctx.cast()?;
        let rate = DXGI_RATIONAL { Numerator: FPS, Denominator: 1 };
        let en = dev.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: w,
            InputHeight: h,
            OutputFrameRate: rate,
            OutputWidth: w,
            OutputHeight: h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        })?;
        let proc = dev.CreateVideoProcessor(&en, 0)?;
        ctx.VideoProcessorSetStreamFrameFormat(&proc, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        // Bit 2: BT.709 matrix. Bits 4-5: 1 is limited range, 2 is full.
        ctx.VideoProcessorSetStreamColorSpace(&proc, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 });
        ctx.VideoProcessorSetOutputColorSpace(&proc, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 | 1 << 4 });
        let mut input = None;
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
        dev.CreateVideoProcessorInputView(&cap.latest, &en, &desc, Some(&mut input))?;
        let mut pool = Vec::new();
        for _ in 0..POOL {
            let t = texture(&cap.dev, w, h, DXGI_FORMAT_NV12, false)?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            let mut v = None;
            dev.CreateVideoProcessorOutputView(&t, &en, &desc, Some(&mut v))?;
            pool.push((t, v.unwrap()));
        }
        Ok(Self { ctx, proc, input: input.unwrap(), pool, next: 0 })
    }

    unsafe fn convert(&mut self) -> Result<ID3D11Texture2D> {
        self.next = (self.next + 1) % POOL;
        let (tex, view) = &self.pool[self.next];
        let mut s = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let r = self.ctx.VideoProcessorBlt(&self.proc, view, 0, std::slice::from_ref(&s));
        ManuallyDrop::drop(&mut s.pInputSurface);
        r?;
        Ok(tex.clone())
    }
}

pub struct Encoder {
    conv: Converter,
    mft: IMFTransform,
    api: ICodecAPI,
    events: IMFMediaEventGenerator,
    want: u32,
    ready: u32,
    frame: i64,
    bitrate: u32,
    patience: Duration,
    _manager: IMFDXGIDeviceManager,
}

unsafe fn video_type(sub: &GUID, w: usize, h: usize) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, sub)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, (FPS as u64) << 32 | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
    t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    Ok(t)
}

impl Encoder {
    pub fn new(cap: &Capture, bitrate: u32) -> Result<Self> {
        unsafe {
            let info = |sub| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
            let (mut list, mut n) = (std::ptr::null_mut(), 0);
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&info(MFVideoFormat_NV12)),
                Some(&info(MFVideoFormat_H264)),
                &mut list,
                &mut n,
            )?;
            let mut found: Vec<IMFActivate> = Vec::new();
            for i in 0..n as usize {
                found.extend(std::ptr::read(list.add(i)));
            }
            CoTaskMemFree(Some(list as *const _));
            let mut last = Error::new(E_FAIL, "no hardware H.264 encoder found");
            for act in found {
                match Self::open(cap, &act, bitrate) {
                    Ok(e) => return Ok(e),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }

    unsafe fn open(cap: &Capture, act: &IMFActivate, bitrate: u32) -> Result<Self> {
        let mft: IMFTransform = act.ActivateObject()?;
        mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let (mut token, mut man) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut man)?;
        let man = man.unwrap();
        man.ResetDevice(&cap.dev, token)?;
        mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, man.as_raw() as usize)?;

        let api: ICodecAPI = mft.cast()?;
        let set = |id: &GUID, v: VARIANT| api.SetValue(id, &v);
        set(&CODECAPI_AVLowLatencyMode, true.into())?;
        set(&CODECAPI_AVEncCommonRateControlMode, (eAVEncCommonRateControlMode_CBR.0 as u32).into())?;
        set(&CODECAPI_AVEncCommonMeanBitRate, bitrate.into())?;
        // Optional tuning: small buffer, and no periodic keyframe bursts.
        let _ = set(&CODECAPI_AVEncCommonBufferSize, (bitrate / FPS * 2).into());
        let _ = set(&CODECAPI_AVEncMPVGOPSize, (FPS * 3600).into());

        let out = video_type(&MFVideoFormat_H264, cap.w, cap.h)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        mft.SetOutputType(0, &out, 0)?;
        mft.SetInputType(0, &video_type(&MFVideoFormat_NV12, cap.w, cap.h)?, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Self { conv: Converter::new(cap)?, events: mft.cast()?, api, mft, want: 0, ready: 0, frame: 0, bitrate, patience: PATIENCE, _manager: man })
    }

    /// Follows the network speed, ignoring small changes.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        if bitrate.abs_diff(self.bitrate) > self.bitrate / 4 {
            self.bitrate = bitrate;
            let set = |id: &GUID, v: u32| unsafe { self.api.SetValue(id, &v.into()) };
            let _ = set(&CODECAPI_AVEncCommonMeanBitRate, bitrate);
            let _ = set(&CODECAPI_AVEncCommonBufferSize, bitrate / FPS * 2);
        }
    }

    unsafe fn pump(&mut self, limit: Duration, done: impl Fn(&Self) -> bool) -> Result<bool> {
        let t = Instant::now();
        while !done(self) {
            match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(e) => match MF_EVENT_TYPE(e.GetType()? as i32) {
                    METransformNeedInput => self.want += 1,
                    METransformHaveOutput => self.ready += 1,
                    _ => {}
                },
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if t.elapsed() > limit {
                        return Ok(false);
                    }
                    std::thread::yield_now();
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Takes one finished picture. Returns true if it is the newest frame.
    unsafe fn collect(&mut self, out: &mut Vec<Vec<u8>>) -> Result<bool> {
        self.ready -= 1;
        let mut o = [MFT_OUTPUT_DATA_BUFFER::default()];
        let mut status = 0;
        let r = self.mft.ProcessOutput(0, &mut o, &mut status);
        let sample = ManuallyDrop::take(&mut o[0].pSample);
        ManuallyDrop::drop(&mut o[0].pEvents);
        r?;
        let Some(s) = sample else { return Ok(false) };
        let b = s.ConvertToContiguousBuffer()?;
        let (mut p, mut n) = (std::ptr::null_mut(), 0);
        b.Lock(&mut p, None, Some(&mut n))?;
        out.push(std::slice::from_raw_parts(p, n as usize).to_vec());
        b.Unlock()?;
        Ok((s.GetSampleTime()? * FPS as i64 + 5_000_000) / 10_000_000 == self.frame)
    }

    /// Encodes the newest captured frame. Returns the packets that are ready
    /// and whether they include this frame.
    pub fn encode(&mut self) -> Result<(Vec<Vec<u8>>, bool)> {
        unsafe {
            // Late pictures are collected while waiting: the encoder accepts
            // nothing new until they have been taken.
            let (mut out, mut current) = (Vec::new(), false);
            while self.want == 0 {
                if !self.pump(Duration::from_millis(500), |e| e.want > 0 || e.ready > 0)? {
                    return Err(Error::new(E_FAIL, "the encoder stopped accepting frames"));
                }
                if self.ready > 0 {
                    self.collect(&mut out)?;
                }
            }
            self.frame += 1;
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &self.conv.convert()?, 0, false)?;
            buf.SetCurrentLength(buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(self.frame * 10_000_000 / FPS as i64)?;
            s.SetSampleDuration(10_000_000 / FPS as i64)?;
            self.mft.ProcessInput(0, &s, 0)?;
            self.want -= 1;

            while !current && self.pump(self.patience, |e| e.ready > 0)? {
                current = self.collect(&mut out)?;
            }
            Ok((out, current))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    /// Needs a screen and a hardware encoder: cargo test -- --ignored
    #[test]
    #[ignore]
    fn encoder_survives_slow_frames_and_bitrate_changes() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        let cap = Capture::new().unwrap();
        let mut e = Encoder::new(&cap, 10_000_000).unwrap();
        let mut packets = 0;
        for i in 0..200 {
            // No patience at all acts like an encoder that is always late.
            e.patience = if i % 40 < 20 { Duration::ZERO } else { PATIENCE };
            e.set_bitrate(if i % 30 < 15 { 5_000_000 } else { 40_000_000 });
            let (p, _) = e.encode().unwrap_or_else(|e| panic!("frame {i}: {e}"));
            packets += p.len();
        }
        e.patience = PATIENCE;
        let (p, current) = e.encode().unwrap();
        assert!(current, "the last frame never came out");
        assert_eq!(packets + p.len(), 201, "pictures went missing");
    }
}
