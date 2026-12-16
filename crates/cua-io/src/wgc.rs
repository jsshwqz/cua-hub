//! Windows.Graphics.Capture as an alternative window-surface backend.
//!
//! `PrintWindow` asks a window to redraw itself into our DC, which works for
//! ordinary apps and survives occlusion, but returns a black rectangle for
//! surfaces that never paint through GDI: hardware-accelerated video, DRM
//! protected content, some GPU-composited games and overlays. WGC captures the
//! compositor's output for the window instead, so those surfaces come through.
//!
//! It is used as a fallback when PrintWindow produces a blank image, or forced
//! with `CUA_HUB_CAPTURE_BACKEND=wgc` for diagnostics. Failures carry the stage
//! that refused, because "WGC did not work" is not actionable while "the window
//! refused a capture item" is. The capture contract (physical pixels,
//! caller-supplied size) is identical for both backends.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use image::RgbaImage;

const WGC_MAX_SESSIONS: usize = 6;
const WGC_SESSION_TTL: Duration = Duration::from_secs(5);

/// Convert a BGRA8 strided surface into a tightly packed [`RgbaImage`] using
/// preallocated row-slice 4-byte chunks (avoiding per-pixel `put_pixel` overhead).
pub(crate) fn bgra_rows_to_rgba_image(
    src: &[u8],
    row_pitch: usize,
    width: u32,
    height: u32,
) -> Option<RgbaImage> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.checked_mul(4)?;
    if row_pitch < row_bytes {
        return None;
    }
    if h > 0 && src.len() < (h - 1).checked_mul(row_pitch)?.checked_add(row_bytes)? {
        return None;
    }
    let mut dst = vec![0u8; row_bytes.checked_mul(h)?];
    for y in 0..h {
        let src_row = &src[y * row_pitch..y * row_pitch + row_bytes];
        let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
        let (src_chunks, _) = src_row.as_chunks::<4>();
        let (dst_chunks, _) = dst_row.as_chunks_mut::<4>();
        for (sp, dp) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
            dp[0] = sp[2]; // R
            dp[1] = sp[1]; // G
            dp[2] = sp[0]; // B
            dp[3] = 255; // opaque A
        }
    }
    RgbaImage::from_raw(width, height, dst)
}

#[cfg(windows)]
struct CachedD3d {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    winrt_device: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
}

#[cfg(windows)]
struct HotCaptureSession {
    item: windows::Graphics::Capture::GraphicsCaptureItem,
    pool: windows::Graphics::Capture::Direct3D11CaptureFramePool,
    session: windows::Graphics::Capture::GraphicsCaptureSession,
    size: windows::Graphics::SizeInt32,
    last_used: Instant,
}

#[cfg(windows)]
impl HotCaptureSession {
    fn close(self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(windows)]
#[derive(Default)]
struct WgcThreadCache {
    d3d: Option<CachedD3d>,
    sessions: HashMap<u32, HotCaptureSession>,
}

#[cfg(windows)]
impl WgcThreadCache {
    fn prune_stale(&mut self, now: Instant) {
        let stale: Vec<u32> = self
            .sessions
            .iter()
            .filter(|(_, s)| now.saturating_duration_since(s.last_used) >= WGC_SESSION_TTL)
            .map(|(k, _)| *k)
            .collect();
        for hwnd in stale {
            if let Some(sess) = self.sessions.remove(&hwnd) {
                sess.close();
            }
        }
    }

    fn evict_lru_if_full(&mut self, incoming_hwnd: u32) {
        if self.sessions.contains_key(&incoming_hwnd) || self.sessions.len() < WGC_MAX_SESSIONS {
            return;
        }
        if let Some(oldest) = self
            .sessions
            .iter()
            .min_by_key(|(_, s)| s.last_used)
            .map(|(k, _)| *k)
        {
            if let Some(sess) = self.sessions.remove(&oldest) {
                sess.close();
            }
        }
    }
}

#[cfg(windows)]
thread_local! {
    static WGC_CACHE: RefCell<Option<WgcThreadCache>> = const { RefCell::new(None) };
}

/// Capture one window's compositor output, or explain which stage failed.
///
/// Reuses a thread-local `ID3D11Device` + 6-window LRU hot capture pool (5s
/// idle TTL) so repeated captures of active windows avoid D3D11/WinRT cold
/// startup latency.
#[cfg(windows)]
pub fn capture_or_error(hwnd: u32, width: u32, height: u32) -> Result<RgbaImage, String> {
    use std::collections::hash_map::Entry;
    use windows::core::{Interface as _, HSTRING};
    use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Win32::Foundation::{HMODULE, HWND};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::RoGetActivationFactory;

    macro_rules! stage {
        ($name:expr, $expr:expr) => {
            match $expr {
                Ok(value) => value,
                Err(error) => return Err(format!("{}: {error}", $name)),
            }
        };
    }

    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };

    WGC_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let cache = guard.get_or_insert_with(WgcThreadCache::default);
        let now = Instant::now();
        cache.prune_stale(now);

        if cache.d3d.is_none() {
            let mut device: Option<ID3D11Device> = None;
            stage!("d3d11 device", unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
            });
            let device = device.ok_or_else(|| "d3d11 device: none returned".to_string())?;
            let context = stage!("immediate context", unsafe { device.GetImmediateContext() });
            let dxgi: IDXGIDevice = stage!("dxgi device", device.cast());
            let inspectable = stage!("winrt device", unsafe {
                CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
            });
            let winrt_device: IDirect3DDevice = stage!("winrt device cast", inspectable.cast());
            cache.d3d = Some(CachedD3d {
                device,
                context,
                winrt_device,
            });
        }

        let (device, context, d3d_device) = {
            let d3d = cache.d3d.as_ref().expect("d3d initialized");
            (
                d3d.device.clone(),
                d3d.context.clone(),
                d3d.winrt_device.clone(),
            )
        };

        // Ensure we have a live hot capture session for this HWND.
        cache.evict_lru_if_full(hwnd);
        if let Entry::Vacant(slot) = cache.sessions.entry(hwnd) {
            let interop: IGraphicsCaptureItemInterop = stage!("capture factory", unsafe {
                RoGetActivationFactory(&HSTRING::from(
                    "Windows.Graphics.Capture.GraphicsCaptureItem",
                ))
            });
            let item: GraphicsCaptureItem = stage!("capture item for window", unsafe {
                interop.CreateForWindow(HWND(hwnd as *mut _))
            });
            let size = stage!("item size", item.Size());
            let pool = stage!(
                "frame pool",
                Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &d3d_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    size,
                )
            );
            let session = stage!("capture session", pool.CreateCaptureSession(&item));
            let _ = session.SetIsCursorCaptureEnabled(false);
            stage!("start capture", session.StartCapture());
            slot.insert(HotCaptureSession {
                item,
                pool,
                session,
                size,
                last_used: now,
            });
        }

        // Acquire the latest frame from the hot pool (recreating if resized).
        let (frame, item_w, item_h) = {
            let entry = cache.sessions.get_mut(&hwnd).expect("session inserted");
            entry.last_used = Instant::now();
            if let Ok(cur_size) = entry.item.Size() {
                if cur_size.Width != entry.size.Width || cur_size.Height != entry.size.Height {
                    let _ = entry.pool.Recreate(
                        &d3d_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        cur_size,
                    );
                    entry.size = cur_size;
                }
            }
            let item_w = entry.size.Width.max(1) as u32;
            let item_h = entry.size.Height.max(1) as u32;

            // Drain any stale queued frame so we get the freshest surface.
            let mut latest = None;
            while let Ok(f) = entry.pool.TryGetNextFrame() {
                if let Some(prev) = latest.replace(f) {
                    let _ = prev.Close();
                }
            }
            let frame = if let Some(f) = latest {
                f
            } else {
                let deadline = Instant::now() + Duration::from_millis(3_000);
                loop {
                    match entry.pool.TryGetNextFrame() {
                        Ok(f) => break f,
                        Err(_) => {
                            if Instant::now() >= deadline {
                                if let Some(dead) = cache.sessions.remove(&hwnd) {
                                    dead.close();
                                }
                                return Err("no frame within 3000ms".to_string());
                            }
                            std::thread::sleep(Duration::from_millis(4));
                        }
                    }
                }
            };
            (frame, item_w, item_h)
        };

        let content = stage!("frame content size", frame.ContentSize());
        let surface = stage!("frame surface", frame.Surface());
        let access: IDirect3DDxgiInterfaceAccess = stage!("dxgi interface access", surface.cast());
        let texture: ID3D11Texture2D =
            stage!("texture from surface", unsafe { access.GetInterface() });

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging: Option<ID3D11Texture2D> = None;
        stage!("staging texture", unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut staging))
        });
        let staging = staging.ok_or_else(|| "staging texture: none returned".to_string())?;

        unsafe { context.CopyResource(&staging, &texture) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        stage!("map staging", unsafe {
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        });
        if mapped.pData.is_null() {
            unsafe { context.Unmap(&staging, 0) };
            let _ = frame.Close();
            return Err("map staging: null data".to_string());
        }
        let copy_w = (content.Width.max(0) as u32)
            .min(desc.Width)
            .min(width.max(item_w));
        let copy_h = (content.Height.max(0) as u32)
            .min(desc.Height)
            .min(height.max(item_h));
        let stride = mapped.RowPitch as usize;
        let total_bytes = if copy_h == 0 {
            0
        } else {
            (copy_h as usize - 1) * stride + copy_w as usize * 4
        };
        let src_slice =
            unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, total_bytes) };
        let out = bgra_rows_to_rgba_image(src_slice, stride, copy_w, copy_h);
        unsafe { context.Unmap(&staging, 0) };
        let _ = frame.Close();
        out.ok_or_else(|| "bgra conversion failed".to_string())
    })
}

/// Capture one window's compositor output. `None` means "unavailable, use
/// another backend"; [`capture_or_error`] carries the reason.
#[cfg(windows)]
pub fn capture(hwnd: u32, width: u32, height: u32) -> Option<RgbaImage> {
    let result = capture_or_error(hwnd, width, height);
    let reason = result.as_ref().err().cloned();
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = reason;
    });
    result.ok()
}

/// Why the last WGC attempt on this thread refused, if it did. A fallback that
/// fails silently teaches the caller nothing, and the stage that refused is the
/// actionable half of the diagnosis — see the module docs.
pub fn take_error() -> Option<String> {
    LAST_ERROR.with(|slot| slot.borrow_mut().take())
}

thread_local! {
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_rows_to_rgba_image_swaps_channels_with_row_padding() {
        // 2x2 image with 12-byte row pitch (8 bytes of pixels + 4 bytes padding).
        let src = [
            // Row 0: (B=10, G=20, R=30, A=0), (B=40, G=50, R=60, A=12), padding
            10, 20, 30, 0, 40, 50, 60, 12, 99, 99, 99, 99,
            // Row 1: (B=70, G=80, R=90, A=1), (B=1, G=2, R=3, A=2), padding
            70, 80, 90, 1, 1, 2, 3, 2, 88, 88, 88, 88,
        ];
        let img = bgra_rows_to_rgba_image(&src, 12, 2, 2).expect("valid conversion");
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [60, 50, 40, 255]);
        assert_eq!(img.get_pixel(0, 1).0, [90, 80, 70, 255]);
        assert_eq!(img.get_pixel(1, 1).0, [3, 2, 1, 255]);
    }
}
