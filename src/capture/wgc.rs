use crate::{
    frames::valid_canvas,
    native::{Area, TargetWindow},
    tr,
};
use anyhow::{Context, Result, ensure};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{IInspectable, Interface, factory},
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

// 录制线程独占 WinRT 和 D3D 资源，最后释放线程的 WinRT 初始化。
struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) enum Target {
    Window(TargetWindow),
    Monitor {
        handle: HMONITOR,
        bounds: Area,
        region: Area,
    },
}

pub(super) struct Capture {
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    token: i64,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    runtime: IDirect3DDevice,
    size: SizeInt32,
    crop: Option<Area>,
    staging: Option<(DXGI_FORMAT, ID3D11Texture2D)>,
    pixels: Vec<u8>,
    _apartment: Apartment,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Capture {
    pub(super) fn start(target: Target, cursor: bool, fps: u32) -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        let apartment = Apartment;
        ensure!(
            GraphicsCaptureSession::IsSupported()?,
            "{}",
            tr("系统不支持图形捕获", "Graphics capture is not supported")
        );
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let (item, size, crop) = match target {
            Target::Window(window) => {
                ensure!(
                    window.available(),
                    "{}",
                    tr("请还原或重新选择窗口。", "Restore or reselect the window.")
                );
                let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(window.hwnd())? };
                let size = item.Size()?;
                (item, size, None)
            }
            Target::Monitor {
                handle,
                bounds,
                region,
            } => {
                let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(handle)? };
                let size = item.Size()?;
                // 只接受与 Win32 物理坐标完全一致的显示器纹理，不做 DPI 比例估算。
                ensure!(
                    (size.Width, size.Height) == (bounds.w, bounds.h),
                    "WGC monitor size"
                );
                let crop = Area {
                    x: region.x - bounds.x,
                    y: region.y - bounds.y,
                    ..region
                };
                (item, size, Some(crop))
            }
        };
        ensure!(
            valid_canvas(size.Width as u32, size.Height as u32),
            "{}",
            tr("录制区域尺寸无效", "Invalid capture dimensions")
        );
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.context("D3D11 device")?;
        let context = context.context("D3D11 context")?;
        let runtime: IDirect3DDevice = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&runtime, FORMAT, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(cursor)?;
        if fps > 60 {
            // 新版系统可解除默认采集间隔；旧系统仍由录制循环限帧。
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });
        }
        // 回调可能在其他线程执行，只发送关闭信号，资源在录制线程释放。
        let closed = Arc::new(AtomicBool::new(false));
        let signal = closed.clone();
        let token = item.Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                signal.store(true, Relaxed);
                Ok(())
            }),
        )?;
        let capture = Self {
            item,
            closed,
            token,
            session,
            pool,
            device,
            context,
            runtime,
            size,
            crop,
            staging: None,
            pixels: Vec::new(),
            _apartment: apartment,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }

    pub(super) fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub(super) fn grab(&mut self, newer_than: i64) -> Result<Option<(i32, i32)>> {
        ensure!(
            !self.closed.load(Relaxed),
            "{}",
            tr(
                "系统已关闭捕获会话，请重新选择窗口。",
                "Capture closed. Reselect the window."
            )
        );
        // 按录制帧率取最新帧；队列为空时 WinRT 成功返回空接口。
        let mut latest = None;
        for _ in 0..2 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => latest = Some(frame),
                Err(e) if e.code() == windows::core::Error::empty().code() => break,
                Err(e) => return Err(e.into()),
            }
        }
        let Some(frame) = latest else {
            unsafe { self.device.GetDeviceRemovedReason()? };
            return Ok(None);
        };
        if newer_than > 0 && frame.SystemRelativeTime()?.Duration <= newer_than {
            return Ok(None);
        }
        let size = frame.ContentSize()?;
        if self.crop.is_some() {
            ensure!(size == self.size, "WGC monitor size changed");
        }
        if size.Width <= 0 || size.Height <= 0 {
            return Ok(None);
        }
        if size != self.size {
            ensure!(
                valid_canvas(size.Width as u32, size.Height as u32),
                "{}",
                tr("窗口尺寸无效", "Invalid window size")
            );
            frame.Close()?;
            self.pool.Recreate(&self.runtime, FORMAT, 2, size)?;
            self.size = size;
            self.staging = None;
            return Ok(None);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let Area { x, y, w, h } = self.crop.unwrap_or(Area {
            x: 0,
            y: 0,
            w: size.Width,
            h: size.Height,
        });
        ensure!(
            x >= 0 && y >= 0 && w > 0 && h > 0 && x <= size.Width - w && y <= size.Height - h,
            "WGC crop"
        );
        let stride = w as usize * 4;
        unsafe {
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            // 帧池的纹理可以带对齐边缘，调整窗口时也可能滞后一帧。
            if desc.Width < (x + w) as u32 || desc.Height < (y + h) as u32 {
                return Ok(None);
            }
            let rgba = match desc.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM
                | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8A8_TYPELESS
                | DXGI_FORMAT_B8G8R8X8_UNORM
                | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB
                | DXGI_FORMAT_B8G8R8X8_TYPELESS => false,
                DXGI_FORMAT_R8G8B8A8_UNORM
                | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                | DXGI_FORMAT_R8G8B8A8_TYPELESS => true,
                _ => anyhow::bail!(
                    "{}: DXGI {} ({} × {}, {w} × {h})",
                    tr("不支持的窗口纹理格式", "Unsupported capture texture format"),
                    desc.Format.0,
                    desc.Width,
                    desc.Height
                ),
            };
            if self
                .staging
                .as_ref()
                .is_none_or(|(format, _)| *format != desc.Format)
            {
                desc.Width = w as u32;
                desc.Height = h as u32;
                desc.ArraySize = 1;
                desc.MipLevels = 1;
                desc.Usage = D3D11_USAGE_STAGING;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                let mut staging = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))?;
                self.staging = Some((desc.Format, staging.context("D3D11 staging texture")?));
                self.pixels.resize(stride * h as usize, 0);
            }
            let (_, staging) = self.staging.as_ref().context("D3D11 staging texture")?;
            // 在 GPU 上裁剪，只把选区回读到 CPU。
            let content = D3D11_BOX {
                left: x as u32,
                top: y as u32,
                right: (x + w) as u32,
                bottom: (y + h) as u32,
                back: 1,
                ..Default::default()
            };
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&content));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            if mapped.pData.is_null() || (mapped.RowPitch as usize) < stride {
                self.context.Unmap(staging, 0);
                anyhow::bail!(
                    "{}",
                    tr("捕获纹理行宽无效", "Invalid capture texture stride")
                );
            }
            // 跳过行尾填充，在一次拷贝中完成通道转换和不透明化。
            for (y, row) in self.pixels.chunks_exact_mut(stride).enumerate() {
                let src = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                let src = std::slice::from_raw_parts(src, stride);
                let pixels = row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0);
                for (dst, &[b, g, r, _]) in pixels {
                    *dst = if rgba { [r, g, b, 255] } else { [b, g, r, 255] };
                }
            }
            self.context.Unmap(staging, 0);
        }
        Ok(Some((w, h)))
    }
}
