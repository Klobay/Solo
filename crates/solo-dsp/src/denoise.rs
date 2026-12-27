//! Noise and room echo removal with DeepFilterNet3.

use anyhow::Result;
use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};

use crate::BLOCK;

static MODEL: &[u8] = include_bytes!("../model/DeepFilterNet3_onnx.tar.gz");

/// Not `Send`: create it on the thread that uses it.
pub struct Denoiser {
    net: DfTract,
}

impl Denoiser {
    /// Loads the network, which takes around half a second.
    pub fn new() -> Result<Self> {
        let params = DfParams::from_bytes(MODEL)?;
        let mut net = DfTract::new(params, &RuntimeParams::default_with_ch(1))?;
        anyhow::ensure!(net.hop_size == BLOCK && net.sr == 48_000, "unexpected model format");
        // By default frames that seem very clean or very noisy skip parts of the
        // network. That cuts into words, so every frame takes the full path.
        net.min_db_thresh = -100.0;
        net.max_db_erb_thresh = 100.0;
        net.max_db_df_thresh = 100.0;
        Ok(Self { net })
    }

    /// Delay between input and output, not counting the block itself.
    pub fn delay(&self) -> usize {
        self.net.fft_size - self.net.hop_size + self.net.lookahead * self.net.hop_size
    }

    /// Most the background may be turned down, in dB.
    pub fn set_limit_db(&mut self, db: f32) {
        self.net.set_atten_lim(db);
    }

    pub fn process(&mut self, x: &mut [f32]) -> Result<()> {
        let input = x.to_vec();
        let input = ArrayView2::from_shape((1, BLOCK), &input)?;
        self.net.process(input, ArrayViewMut2::from_shape((1, BLOCK), x)?)?;
        Ok(())
    }
}
