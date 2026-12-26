use super::Handle;
use crate::encode::EncodedFile;
use anyhow::{Result, ensure};
use futures::channel::oneshot;
use std::{
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};
use windows::{Win32::Media::MediaFoundation::*, core::PCWSTR};
use windows_core::implement;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

// 暂停或拖动进度条时，即使收到上一轮播放结束事件也不自动重播。
#[implement(IMFPMediaPlayerCallback)]
struct Events(Mutex<Option<oneshot::Sender<String>>>, Arc<AtomicBool>);

impl IMFPMediaPlayerCallback_Impl for Events_Impl {
    fn OnMediaPlayerEvent(&self, header: *const MFP_EVENT_HEADER) {
        let Some(event) = (unsafe { header.as_ref() }) else {
            return;
        };
        let mut result = event.hrEvent.ok();
        if result.is_ok()
            && event.eEventType == MFP_EVENT_TYPE_PLAYBACK_ENDED
            && self.1.load(Relaxed)
            && let Some(player) = event.pMediaPlayer.as_ref()
        {
            result = unsafe { player.Play() };
        }
        if let Err(error) = result
            && let Ok(mut sender) = self.0.lock()
            && let Some(tx) = sender.take()
        {
            let _ = tx.send(error.to_string());
        }
    }
}

// 使用预览窗口内的子窗口播放最终 MP4，让系统同步音轨和可变时长的视频样本。
pub struct VideoPlayer {
    child: HWND,
    player: Option<IMFPMediaPlayer>,
    dimensions: (u32, u32),
    playing: Arc<AtomicBool>,
    _file: Arc<EncodedFile>,
}

impl VideoPlayer {
    pub const CONTROLS_HEIGHT: f32 = 44.;

    pub fn new(
        parent: Handle,
        file: Arc<EncodedFile>,
        dimensions: (u32, u32),
    ) -> Result<(Self, oneshot::Receiver<String>)> {
        let path: Vec<_> = file.path.as_os_str().encode_wide().chain([0]).collect();
        let (tx, errors) = oneshot::channel();
        let playing = Arc::new(AtomicBool::new(true));
        let events: IMFPMediaPlayerCallback = Events(Mutex::new(Some(tx)), playing.clone()).into();
        unsafe {
            let child = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                windows_sys::w!("STATIC"),
                null(),
                WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent.raw(),
                null_mut(),
                null_mut(),
                null(),
            );
            ensure!(!child.is_null(), "{}", std::io::Error::last_os_error());
            let mut video = Self {
                child,
                player: None,
                dimensions,
                playing,
                _file: file,
            };
            video.fit(parent);
            MFPCreateMediaPlayer(
                PCWSTR(path.as_ptr()),
                true,
                MFP_OPTION_NONE,
                &events,
                Some(windows::Win32::Foundation::HWND(child)),
                Some(&mut video.player),
            )?;
            Ok((video, errors))
        }
    }

    pub fn position(&self) -> Option<u64> {
        let position = unsafe {
            self.player
                .as_ref()?
                .GetPosition(&MFP_POSITIONTYPE_100NS)
                .ok()?
        };
        u64::try_from(&position).ok().map(|n| n / 10_000)
    }

    pub fn seek(&self, ms: u64) -> Result<()> {
        let value =
            windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(ms as i64 * 10_000);
        unsafe {
            self.player
                .as_ref()
                .unwrap()
                .SetPosition(&MFP_POSITIONTYPE_100NS, &value)?;
        }
        Ok(())
    }

    pub fn set_playing(&self, playing: bool) -> Result<()> {
        let player = self.player.as_ref().unwrap();
        let previous = self.playing.swap(playing, Relaxed);
        let result = unsafe {
            if playing {
                player.Play()
            } else {
                player.Pause()
            }
        };
        if let Err(err) = result {
            self.playing.store(previous, Relaxed);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn fit(&self, parent: Handle) {
        let client = parent.client();
        unsafe {
            let scale = GetDpiForWindow(parent.raw()) as f32 / 96.;
            let edge = scale.ceil() as i32;
            let top = (39. * scale).round() as i32;
            let available_h =
                client.h - top - edge - (Self::CONTROLS_HEIGHT * scale).round() as i32;
            let width = (client.w - edge * 2).clamp(1, self.dimensions.0 as i32);
            let height = available_h.clamp(1, self.dimensions.1 as i32);
            SetWindowPos(
                self.child,
                HWND_TOP,
                (client.w - width) / 2,
                top + (available_h - height) / 2,
                width,
                height,
                SWP_NOACTIVATE,
            );
            if let Some(player) = &self.player {
                let _ = player.UpdateVideo();
            }
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        unsafe {
            if let Some(player) = self.player.take() {
                let _ = player.Shutdown();
            }
            if IsWindow(self.child) != 0 {
                DestroyWindow(self.child);
            }
        }
    }
}
