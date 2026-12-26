use super::{
    Area, Handle, Surface,
    border::{BLUE, WIDTH},
};
use anyhow::{Result, ensure};
use std::{
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows::{
    System::DispatcherQueueController,
    UI::{
        Color,
        Composition::{Core::CompositorController, Desktop::DesktopWindowTarget, SpriteVisual},
    },
    Win32::System::WinRT::{
        Composition::ICompositorDesktopInterop, CreateDispatcherQueueController, DQTAT_COM_NONE,
        DQTYPE_THREAD_CURRENT, DispatcherQueueOptions, RO_INIT_SINGLETHREADED, RoInitialize,
        RoUninitialize,
    },
    core::Interface,
};
use windows_future::AsyncStatus;
use windows_numerics::{Vector2, Vector3};
use windows_sys::Win32::{
    Foundation::*, System::SystemServices::SS_NOTIFY, UI::WindowsAndMessaging::*,
};

const SHADE: [u8; 4] = [0, 0, 0, 85];

// 按桌面堆叠顺序缓存窗口可见边界，鼠标移动时只做矩形命中判断。
pub(super) struct WindowAreas {
    screen: Area,
    rects: Vec<Area>,
    refreshed: Option<Instant>,
}

impl WindowAreas {
    pub fn new(screen: Area) -> Self {
        Self {
            screen,
            rects: Vec::new(),
            refreshed: None,
        }
    }

    pub fn at(&mut self, point: POINT) -> Area {
        if self
            .refreshed
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(200))
        {
            let screen = self.screen;
            self.rects.clear();
            for window in Handle::top_windows() {
                if window.minimized() {
                    continue;
                }
                let bounds = window.bounds();
                let x = bounds.x.max(screen.x);
                let y = bounds.y.max(screen.y);
                let w = (bounds.x + bounds.w).min(screen.x + screen.w) - x;
                let h = (bounds.y + bounds.h).min(screen.y + screen.h) - y;
                if w >= 8 && h >= 8 {
                    self.rects.push(Area { x, y, w, h });
                }
            }
            self.refreshed = Some(Instant::now());
        }
        self.rects
            .iter()
            .copied()
            .find(|a| (a.x..a.x + a.w).contains(&point.x) && (a.y..a.y + a.h).contains(&point.y))
            .unwrap_or_default()
    }
}

pub(super) struct SelectionOverlay {
    pub hwnd: HWND,
    screen: Area,
    renderer: Renderer,
}

enum Renderer {
    Composition(Scene),
    Bitmap(Bitmap),
}

impl SelectionOverlay {
    pub fn new(screen: Area) -> Result<Self> {
        // 两种绘制方式需要不同的窗口扩展样式，初始化失败时重建兼容窗口。
        Self::open(screen, true).or_else(|_| Self::open(screen, false))
    }

    fn open(screen: Area, composed: bool) -> Result<Self> {
        let style = if composed {
            WS_EX_NOREDIRECTIONBITMAP
        } else {
            WS_EX_LAYERED
        };
        let hwnd = unsafe {
            CreateWindowExW(
                style | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP | SS_NOTIFY,
                screen.x,
                screen.y,
                screen.w,
                screen.h,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        ensure!(
            !hwnd.is_null(),
            "{}",
            crate::tr("不能创建选区窗口", "Cannot create selection window")
        );
        let renderer = if composed {
            Scene::new(hwnd, screen).map(Renderer::Composition)
        } else {
            Bitmap::new(screen).and_then(|bitmap| {
                bitmap.show(hwnd)?;
                Ok(Renderer::Bitmap(bitmap))
            })
        };
        match renderer {
            Ok(renderer) => Ok(Self {
                hwnd,
                screen,
                renderer,
            }),
            Err(err) => {
                unsafe {
                    DestroyWindow(hwnd);
                }
                Err(err)
            }
        }
    }

    pub fn update(&mut self, area: Area) -> Result<()> {
        // 贴到桌面边缘时将预览线向内移，保证全屏窗口也能看到蓝框。录制范围保持原值。
        let x = area.x - self.screen.x;
        let y = area.y - self.screen.y;
        let area = if area.w >= 8 && area.h >= 8 {
            Area {
                x: x.max(WIDTH),
                y: y.max(WIDTH),
                w: (x + area.w).min(self.screen.w - WIDTH) - x.max(WIDTH),
                h: (y + area.h).min(self.screen.h - WIDTH) - y.max(WIDTH),
            }
        } else {
            Area { x, y, ..area }
        };
        match &mut self.renderer {
            Renderer::Composition(scene) => scene.update(area),
            Renderer::Bitmap(bitmap) => bitmap.update(self.hwnd, area),
        }
    }
}

impl Drop for SelectionOverlay {
    fn drop(&mut self) {
        if let Renderer::Composition(scene) = &self.renderer {
            let _ = scene.target.Close();
        }
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

struct Queue(DispatcherQueueController);

impl Drop for Queue {
    fn drop(&mut self) {
        // 当前框选线程拥有消息队列，退出前继续派发关闭队列所需的消息。
        if let Ok(action) = self.0.ShutdownQueueAsync() {
            let mut msg = MSG::default();
            while action.Status() == Ok(AsyncStatus::Started) {
                unsafe {
                    if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        DispatchMessageW(&msg);
                    } else {
                        MsgWaitForMultipleObjectsEx(
                            0,
                            null(),
                            10,
                            QS_ALLINPUT,
                            MWMO_INPUTAVAILABLE,
                        );
                    }
                }
            }
        }
    }
}

// 遮罩分为选区外的四块，蓝线使用另外四块。桌面合成器只接收几何变化。
struct Scene {
    screen: Area,
    parts: Vec<SpriteVisual>,
    previous: [Area; 8],
    target: DesktopWindowTarget,
    controller: CompositorController,
    _queue: Queue,
    _apartment: Apartment,
}

impl Scene {
    fn new(hwnd: HWND, screen: Area) -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_SINGLETHREADED)?;
        }
        let apartment = Apartment;
        let queue = Queue(unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            })?
        });
        let controller = CompositorController::new()?;
        let compositor = controller.Compositor()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe {
            interop.CreateDesktopWindowTarget(windows::Win32::Foundation::HWND(hwnd), true)?
        };
        let root = compositor.CreateContainerVisual()?;
        root.SetSize(Vector2 {
            X: screen.w as f32,
            Y: screen.h as f32,
        })?;
        let children = root.Children()?;
        let mut parts = Vec::with_capacity(8);
        for [b, g, r, a] in [SHADE, BLUE] {
            let brush = compositor.CreateColorBrushWithColor(Color {
                A: a,
                R: r,
                G: g,
                B: b,
            })?;
            for _ in 0..4 {
                let visual = compositor.CreateSpriteVisual()?;
                visual.SetBrush(&brush)?;
                children.InsertAtTop(&visual)?;
                parts.push(visual);
            }
        }
        target.SetRoot(&root)?;
        let mut scene = Self {
            screen,
            parts,
            previous: [Area::default(); 8],
            target,
            controller,
            _queue: queue,
            _apartment: apartment,
        };
        scene.update(Area::default())?;
        Ok(scene)
    }

    fn update(&mut self, area: Area) -> Result<()> {
        let Area { x, y, w, h } = area;
        let (sw, sh) = (self.screen.w, self.screen.h);
        let mut rects = [Area::default(); 8];
        if w == 0 || h == 0 {
            rects[0] = Area {
                x: 0,
                y: 0,
                w: sw,
                h: sh,
            };
        } else {
            let (right, bottom) = (x + w, y + h);
            let b = WIDTH;
            rects = [
                Area {
                    x: 0,
                    y: 0,
                    w: sw,
                    h: y,
                },
                Area {
                    x: 0,
                    y: bottom,
                    w: sw,
                    h: sh - bottom,
                },
                Area { x: 0, y, w: x, h },
                Area {
                    x: right,
                    y,
                    w: sw - right,
                    h,
                },
                Area {
                    x: x - b,
                    y: y - b,
                    w: w + b * 2,
                    h: b,
                },
                Area {
                    x: x - b,
                    y: bottom,
                    w: w + b * 2,
                    h: b,
                },
                Area {
                    x: x - b,
                    y,
                    w: b,
                    h,
                },
                Area {
                    x: right,
                    y,
                    w: b,
                    h,
                },
            ];
        }
        if self.previous == rects {
            return Ok(());
        }
        for ((visual, old), rect) in self.parts.iter().zip(self.previous).zip(rects) {
            if (old.x, old.y) != (rect.x, rect.y) {
                visual.SetOffset(Vector3 {
                    X: rect.x as f32,
                    Y: rect.y as f32,
                    Z: 0.,
                })?;
            }
            if (old.w, old.h) != (rect.w, rect.h) {
                visual.SetSize(Vector2 {
                    X: rect.w.max(0) as f32,
                    Y: rect.h.max(0) as f32,
                })?;
            }
        }
        self.controller.Commit()?;
        self.previous = rects;
        Ok(())
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = self.controller.Close();
    }
}

// 系统合成不可用时沿用单张分层位图。
struct Bitmap {
    surface: Surface,
    screen: Area,
    selection: Area,
}

impl Bitmap {
    pub fn new(screen: Area) -> Result<Self> {
        let mut surface = Surface::new(screen.w, screen.h)?;
        // 先填一行，再按块复制，避免大屏下逐像素初始化延迟接收鼠标消息。
        let bytes = surface.bytes_mut();
        let mut filled = screen.w as usize * 4;
        bytes[..filled].as_chunks_mut::<4>().0.fill(SHADE);
        while filled < bytes.len() {
            let n = filled.min(bytes.len() - filled);
            bytes.copy_within(..n, filled);
            filled += n;
        }
        Ok(Self {
            surface,
            screen,
            selection: Area::default(),
        })
    }

    pub fn show(&self, hwnd: HWND) -> Result<()> {
        self.surface.present(hwnd, self.screen)
    }

    pub fn update(&mut self, hwnd: HWND, mut area: Area) -> Result<()> {
        if area.w == 0 || area.h == 0 {
            area = Area::default();
        }
        if self.selection == area {
            return Ok(());
        }
        let (w, h) = self.surface.size();
        let bounds = |a: Area, pad: i32| {
            if a.w == 0 || a.h == 0 {
                return RECT::default();
            }
            RECT {
                left: (a.x - pad).clamp(0, w),
                top: (a.y - pad).clamp(0, h),
                right: (a.x + a.w + pad).clamp(0, w),
                bottom: (a.y + a.h + pad).clamp(0, h),
            }
        };
        let old = bounds(self.selection, WIDTH);
        let outer = bounds(area, WIDTH);
        let inner = bounds(area, 0);
        let pixels = self.surface.bytes_mut().as_chunks_mut::<4>().0;
        // 只填充两个矩形的差集，保留新旧选区重叠的透明部分。
        let mut fill_except = |r: RECT, keep: RECT, color: [u8; 4]| {
            for y in r.top..r.bottom {
                let start = (y * w) as usize;
                let row = &mut pixels[start..start + w as usize];
                let left = r.left as usize;
                let right = r.right as usize;
                if (keep.top..keep.bottom).contains(&y) {
                    row[left..keep.left.clamp(r.left, r.right) as usize].fill(color);
                    row[keep.right.clamp(r.left, r.right) as usize..right].fill(color);
                } else {
                    row[left..right].fill(color);
                }
            }
        };
        fill_except(old, outer, SHADE);
        // 分层窗口的全透明像素会穿透鼠标，保留最低一级透明度接收整窗单击。
        fill_except(inner, bounds(self.selection, 0), [0, 0, 0, 1]);
        fill_except(outer, inner, BLUE);
        // 内存里只改变化的部分，向系统始终提交包含位置和尺寸的完整画面。
        self.show(hwnd)?;
        self.selection = area;
        Ok(())
    }
}
