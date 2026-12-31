//! The screen as it changes, scaled and put together on the graphics card.
use super::encode::Encoder;
use crate::remote::{Ask, Camera, Shot, Tell, View};
use anyhow::{Result, bail};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

/// The clock of `Picture::at`, in microseconds. Not made yet.
pub fn clock() -> i64 {
    0
}

/// The one everything here and in the encoder uses, from any thread. Not made yet.
fn device() -> Result<ID3D11Device> {
    bail!("Dive can't show this PC's screen on a phone yet")
}

struct Screen {
    encoder: Encoder,
    /// As large as the view, with all its displays in it.
    latest: Option<ID3D11Texture2D>,
    tell: Tell,
}

/// Shows `view` until the camera is dropped. Takes a moment, so not for async code.
pub fn watch(view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>> {
    let device = device()?;
    Ok(Box::new(Screen { encoder: Encoder::new(&device, view.w, view.h, rate)?, latest: None, tell }))
}

impl Camera for Screen {
    fn take(&mut self, ask: Ask) -> bool {
        let Some(picture) = &self.latest else { return false };
        let encoded = self.encoder.encode(picture, clock(), ask, self.tell.clone());
        if let Err(e) = &encoded {
            tracing::warn!("{e:#}");
            (self.tell)(Shot::Stopped { by_user: false });
        }
        encoded.is_ok()
    }
}
