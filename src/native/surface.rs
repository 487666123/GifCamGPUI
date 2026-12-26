use super::Area;
use anyhow::{Result, ensure};
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub(super) fn ui_font(height: i32) -> Result<HFONT> {
    let font = unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            FW_MEDIUM as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_TT_ONLY_PRECIS.into(),
            CLIP_DEFAULT_PRECIS.into(),
            CLEARTYPE_QUALITY.into(),
            DEFAULT_PITCH.into(),
            windows_sys::w!("Microsoft YaHei UI"),
        )
    };
    ensure!(!font.is_null(), "{}", std::io::Error::last_os_error());
    Ok(font)
}

// 框选遮罩和屏幕采集共用自顶向下的 32 位 DIB，各自持有独立的缓冲区。
#[derive(Default)]
pub(crate) struct Surface {
    pub screen: HDC,
    pub dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    ptr: *mut u8,
    w: i32,
    h: i32,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.original.is_null() {
                SelectObject(self.dc, self.original);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.screen.is_null() {
                ReleaseDC(null_mut(), self.screen);
            }
        }
    }
}

impl Surface {
    pub fn new(w: i32, h: i32) -> Result<Self> {
        ensure!(
            w > 0 && h > 0 && w <= 65535 && h <= 65535 && (w as i64 * h as i64) <= 100_000_000,
            "{}",
            crate::tr("录制区域尺寸无效", "Invalid capture dimensions")
        );
        let mut s = Self {
            w,
            h,
            ..Default::default()
        };
        unsafe {
            s.screen = GetDC(null_mut());
            ensure!(
                !s.screen.is_null(),
                "{}",
                crate::tr("无法访问屏幕", "Cannot access the screen")
            );
            s.dc = CreateCompatibleDC(s.screen);
            ensure!(
                !s.dc.is_null(),
                "{}",
                crate::tr("无法创建设备上下文", "Cannot create a device context")
            );
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ptr = null_mut();
            s.bitmap = CreateDIBSection(s.screen, &info, DIB_RGB_COLORS, &mut ptr, null_mut(), 0);
            ensure!(
                !s.bitmap.is_null() && !ptr.is_null(),
                "{}",
                crate::tr("分配位图缓冲区失败", "Cannot allocate bitmap buffer")
            );
            s.original = SelectObject(s.dc, s.bitmap);
            ensure!(
                !s.original.is_null(),
                "{}",
                crate::tr("选择位图失败", "Cannot select bitmap")
            );
            s.ptr = ptr.cast();
        }
        Ok(s)
    }

    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        if self.ptr.is_null() {
            return &mut [];
        }
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.ptr, self.w as usize * self.h as usize * 4)
        }
    }

    // 位图使用预乘 BGRA，内容与窗口坐标在同一次调用中更新。
    pub fn present(&self, hwnd: HWND, bounds: Area) -> Result<()> {
        self.present_alpha(hwnd, bounds, 255)
    }

    pub fn present_alpha(&self, hwnd: HWND, bounds: Area, alpha: u8) -> Result<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let pos = POINT {
            x: bounds.x,
            y: bounds.y,
        };
        let size = SIZE {
            cx: bounds.w,
            cy: bounds.h,
        };
        ensure!(
            unsafe {
                UpdateLayeredWindow(
                    hwnd,
                    self.screen,
                    &pos,
                    &size,
                    self.dc,
                    &POINT::default(),
                    0,
                    &blend,
                    ULW_ALPHA,
                )
            } != 0,
            "{}: {}",
            crate::tr("绘制选区失败", "Cannot draw selection"),
            std::io::Error::last_os_error()
        );
        Ok(())
    }
}
