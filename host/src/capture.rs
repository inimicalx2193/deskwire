//! Desktop and pointer capture through Windows Desktop Duplication.

use deskwire_core::wire::Msg;
use windows::{
    core::{Error, Interface, Result},
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
};

pub struct Capture {
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    /// GPU copy of the newest frame, also the video encoder's input.
    pub latest: ID3D11Texture2D,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    pub w: usize,
    pub h: usize,
}

#[derive(Default)]
pub struct Update {
    /// True when `px` was refreshed.
    pub image: bool,
    pub pointer: Vec<Msg>,
}

impl Capture {
    /// Uses the first display that allows duplication.
    pub fn new() -> Result<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut last = Error::from(DXGI_ERROR_NOT_FOUND);
        for ai in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(ai) }) else { break };
            for oi in 0.. {
                let Ok(output) = (unsafe { adapter.EnumOutputs(oi) }) else { break };
                match unsafe { Self::open(&adapter, &output) } {
                    Ok(c) => return Ok(c),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    unsafe fn open(adapter: &IDXGIAdapter1, output: &IDXGIOutput) -> Result<Self> {
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        // The video encoder uses the device from its own threads.
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let dup = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev)?;
        let mode = dup.GetDesc().ModeDesc;
        let (w, h) = (mode.Width, mode.Height);
        Ok(Self {
            latest: texture(&dev, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, false)?,
            staging: texture(&dev, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, true)?,
            dev,
            ctx,
            dup,
            w: w as usize,
            h: h as usize,
        })
    }

    /// Waits up to `ms` for a change. `force` reads the image even when only
    /// the pointer changed, for the first frame after starting.
    pub fn next(&self, ms: u32, force: bool, px: &mut [u8]) -> Result<Update> {
        let mut out = Update::default();
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        unsafe {
            match self.dup.AcquireNextFrame(ms, &mut info, &mut res) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(out),
                r => r?,
            }
            let r = self.take(&info, res, force, px, &mut out);
            self.dup.ReleaseFrame()?;
            r?;
        }
        Ok(out)
    }

    unsafe fn take(&self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>, force: bool, px: &mut [u8], out: &mut Update) -> Result<()> {
        if info.LastMouseUpdateTime != 0 {
            out.pointer.push(Msg::PointerVisible(info.PointerPosition.Visible.as_bool()));
        }
        if info.PointerShapeBufferSize > 0 {
            let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
            let (mut used, mut shape) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            self.dup.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr() as *mut _, &mut used, &mut shape)?;
            out.pointer.extend(pointer_picture(&shape, &buf));
        }
        if info.LastPresentTime == 0 && !force {
            return Ok(());
        }
        let Some(res) = res else { return Ok(()) };
        self.ctx.CopyResource(&self.latest, &res.cast::<ID3D11Texture2D>()?);
        self.ctx.CopyResource(&self.staging, &self.latest);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        for (y, row) in px.chunks_exact_mut(self.w * 4).enumerate() {
            let src = (m.pData as *const u8).add(y * m.RowPitch as usize);
            std::ptr::copy_nonoverlapping(src, row.as_mut_ptr(), row.len());
        }
        self.ctx.Unmap(&self.staging, 0);
        out.image = true;
        Ok(())
    }
}

pub fn texture(dev: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT, staging: bool) -> Result<ID3D11Texture2D> {
    let mut d = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: format, ..Default::default() };
    d.SampleDesc.Count = 1;
    if staging {
        d.Usage = D3D11_USAGE_STAGING;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    } else {
        d.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
    }
    let mut t = None;
    unsafe { dev.CreateTexture2D(&d, None, Some(&mut t))? };
    Ok(t.unwrap())
}

/// Converts the three Windows pointer formats to plain RGBA. Pixels that
/// invert the screen have no RGBA equivalent and become black.
fn pointer_picture(s: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, b: &[u8]) -> Option<Msg> {
    let (w, pitch) = (s.Width as usize, s.Pitch as usize);
    let mono = s.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
    let masked = s.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;
    // Monochrome shapes hold an AND mask followed by an XOR mask.
    let h = if mono { s.Height as usize / 2 } else { s.Height as usize };
    if w == 0 || h == 0 || b.len() < pitch * s.Height as usize {
        return None;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let p = if mono {
                let bit = |row: usize| b[row * pitch + x / 8] >> (7 - x % 8) & 1 == 1;
                match (bit(y), bit(y + h)) {
                    (false, false) => [0, 0, 0, 255],
                    (false, true) => [255; 4],
                    (true, false) => [0; 4],
                    (true, true) => [0, 0, 0, 255],
                }
            } else {
                let c = &b[y * pitch + x * 4..][..4];
                match (masked, c[3], &c[..3]) {
                    (false, a, _) => [c[2], c[1], c[0], a],
                    (true, 0, _) => [c[2], c[1], c[0], 255],
                    (true, _, [0, 0, 0]) => [0; 4],
                    (true, _, _) => [0, 0, 0, 255],
                }
            };
            rgba.extend(p);
        }
    }
    let hot = |v: i32| v.clamp(0, u16::MAX as i32) as u16;
    Some(Msg::Pointer { w: w as u16, h: h as u16, hot_x: hot(s.HotSpot.x), hot_y: hot(s.HotSpot.y), rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_pointer_is_converted() {
        let s = DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: 1, Width: 8, Height: 2, Pitch: 1, ..Default::default() };
        // Pixels: black, white, clear, inverted, then clear.
        let Some(Msg::Pointer { w, h, rgba, .. }) = pointer_picture(&s, &[0b0011_1111, 0b0101_0000]) else { panic!() };
        assert_eq!((w, h), (8, 1));
        assert_eq!(rgba[..16], [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 255]);
        assert!(pointer_picture(&s, &[0]).is_none());
    }
}
