//! H.264 for one picture size, each picture ready as soon as it is encoded.
use crate::remote::{Ask, Tell};
use anyhow::{Result, bail};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

pub(super) struct Encoder;

impl Encoder {
    /// Not made yet.
    pub fn new(_device: &ID3D11Device, w: usize, h: usize, _rate: u32) -> Result<Self> {
        bail!("This PC can't encode a {w}x{h} picture yet")
    }

    /// Takes BGRA of the encoder's own size and is done with it on return. Answers through `tell`,
    /// later and from any thread. Not made yet.
    pub fn encode(&mut self, _image: &ID3D11Texture2D, _at: i64, _ask: Ask, _tell: Tell) -> Result<()> {
        bail!("This PC can't encode pictures yet")
    }
}
