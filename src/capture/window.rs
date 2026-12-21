use crate::{native::TargetWindow, tr};
use anyhow::{Context, Result, ensure};
use windows::{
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
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{Interface, factory},
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

// 录制线程独占 WinRT 和 D3D 资源，最后释放线程的 WinRT 初始化。
struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) struct WindowCapture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    runtime: IDirect3DDevice,
    size: SizeInt32,
    staging: Option<(DXGI_FORMAT, ID3D11Texture2D)>,
    pixels: Vec<u8>,
    _apartment: Apartment,
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn validate(size: SizeInt32) -> Result<()> {
    let (w, h) = (size.Width, size.Height);
    ensure!(
        w > 0 && h > 0 && w <= 65535 && h <= 65535 && i64::from(w) * i64::from(h) <= 100_000_000,
        "{}",
        tr("窗口尺寸无效", "Invalid window size")
    );
    Ok(())
}

impl WindowCapture {
    pub(super) fn start(target: TargetWindow, cursor: bool) -> Result<Self> {
        ensure!(
            target.available(),
            "{}",
            tr("请还原或重新选择窗口。", "Restore or reselect the window.")
        );
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        let apartment = Apartment;
        ensure!(
            GraphicsCaptureSession::IsSupported()?,
            "{}",
            tr("系统不支持窗口录制", "Window capture is not supported")
        );
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(target.hwnd())? };
        let size = item.Size()?;
        validate(size)?;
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
        session.StartCapture()?;
        Ok(Self {
            session,
            pool,
            device,
            context,
            runtime,
            size,
            staging: None,
            pixels: Vec::new(),
            _apartment: apartment,
        })
    }

    pub(super) fn grab(&mut self) -> Result<Option<(i32, i32, &[u8])>> {
        // 按录制帧率取最新帧；队列为空时 WinRT 成功返回空接口。
        let mut latest = None;
        for _ in 0..2 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => latest = Some(frame),
                Err(e) if e.code() == windows::core::Error::empty().code() => break,
                Err(e) => return Err(e.into()),
            }
        }
        let Some(frame) = latest else { return Ok(None) };
        let size = frame.ContentSize()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Ok(None);
        }
        validate(size)?;
        if size != self.size {
            frame.Close()?;
            self.pool.Recreate(&self.runtime, FORMAT, 2, size)?;
            self.size = size;
            self.staging = None;
            return Ok(None);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let (w, h) = (size.Width, size.Height);
        let stride = w as usize * 4;
        let rgba = unsafe {
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            // 帧池的纹理可以带对齐边缘，调整窗口时也可能滞后一帧。
            if desc.Width < w as u32 || desc.Height < h as u32 {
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
            let content = D3D11_BOX {
                right: w as u32,
                bottom: h as u32,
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
                    tr("窗口纹理行宽无效", "Invalid capture texture stride")
                );
            }
            // GPU 行间可能有对齐填充，只拷贝实际宽度的 BGRA 数据。
            for (y, row) in self.pixels.chunks_exact_mut(stride).enumerate() {
                let src = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, row.as_mut_ptr(), stride);
            }
            self.context.Unmap(staging, 0);
            rgba
        };
        for p in self.pixels.as_chunks_mut::<4>().0 {
            if rgba {
                p.swap(0, 2);
            }
            p[3] = 255;
        }
        Ok(Some((w, h, &self.pixels)))
    }
}
