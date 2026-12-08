//! Lightweight Medusa / Multi-Token Prediction (MTP) speculative draft heads.
//!
//! Loads an optional zero-copy memory-mapped `.mtp` sidecar file placed next to
//! a GGUF model (`<model.gguf>.mtp`) and predicts `n_heads` draft tokens
//! (`t+2, t+3, ...`) from the base model's last hidden state `h` in a single
//! pass. Every draft token is verified against the base model's exact argmax in
//! `LlamaCppModel::run_greedy`, so generation remains 100% lossless.
//!
//! Binary format (`KMTP` v1, little-endian):
//! - Header (24 bytes):
//!   - `magic`: `[u8; 4]` = `b"KMTP"`
//!   - `version`: `u32` = `1`
//!   - `n_heads`: `u32` (typically 2 or 3)
//!   - `d_model`: `u32` (e.g. 768 or 1024)
//!   - `vocab_size`: `u32`
//!   - `flags`: `u32` (reserved, 0)
//! - For each head `0..n_heads`:
//!   - `fc_weight`: `[f32; d_model * d_model]` (row-major)
//!   - `fc_bias`: `[f32; d_model]`
//!   - `ln_weight`: `[f32; d_model]`
//!   - `ln_bias`: `[f32; d_model]`
//! - Shared quantized `lm_head`:
//!   - `lm_scales`: `[f32; vocab_size]` (per-row absmax / 127.0)
//!   - `lm_weights`: `[i8; vocab_size * d_model]` (row-major)

use std::fs::File;
use std::path::Path;

use llama_cpp_2::token::LlamaToken;
use memmap2::Mmap;

use super::error::KanjiError;

const MAGIC: &[u8; 4] = b"KMTP";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 24;

/// Memory-mapped Medusa / MTP sidecar heads for lossless speculative decoding.
pub(crate) struct MtpHeads {
    mmap: Mmap,
    n_heads: usize,
    d_model: usize,
    vocab_size: usize,
    heads_offset: usize,
    scales_offset: usize,
    weights_offset: usize,
}

impl MtpHeads {
    /// Load an `.mtp` sidecar file via zero-copy `mmap`.
    pub(crate) fn load(path: &Path) -> std::result::Result<Self, KanjiError> {
        let file = File::open(path)
            .map_err(|e| KanjiError::ModelLoad(format!("open MTP sidecar: {e}").into()))?;
        // SAFETY: sidecar files are read-only static model artifacts.
        let mmap = unsafe { Mmap::map(&file) }
            .map_err(|e| KanjiError::ModelLoad(format!("mmap MTP sidecar: {e}").into()))?;

        if mmap.len() < HEADER_LEN || &mmap[0..4] != MAGIC {
            return Err(KanjiError::ModelLoad("invalid KMTP magic".into()));
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes([mmap[off], mmap[off + 1], mmap[off + 2], mmap[off + 3]])
        };
        let version = read_u32(4);
        if version != VERSION {
            return Err(KanjiError::ModelLoad(
                format!("unsupported KMTP version: {version}").into(),
            ));
        }
        let n_heads = read_u32(8) as usize;
        let d_model = read_u32(12) as usize;
        let vocab_size = read_u32(16) as usize;
        if n_heads == 0 || d_model == 0 || vocab_size == 0 {
            return Err(KanjiError::ModelLoad("invalid KMTP dimensions".into()));
        }

        let head_floats = d_model
            .checked_mul(d_model)
            .and_then(|v| v.checked_add(d_model * 3))
            .ok_or_else(|| KanjiError::ModelLoad("KMTP head size overflow".into()))?;
        let heads_bytes = n_heads
            .checked_mul(head_floats)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| KanjiError::ModelLoad("KMTP heads byte overflow".into()))?;
        let scales_bytes = vocab_size
            .checked_mul(4)
            .ok_or_else(|| KanjiError::ModelLoad("KMTP scales overflow".into()))?;
        let weights_bytes = vocab_size
            .checked_mul(d_model)
            .ok_or_else(|| KanjiError::ModelLoad("KMTP weights overflow".into()))?;

        let heads_offset = HEADER_LEN;
        let scales_offset = heads_offset
            .checked_add(heads_bytes)
            .ok_or_else(|| KanjiError::ModelLoad("KMTP offset overflow".into()))?;
        let weights_offset = scales_offset
            .checked_add(scales_bytes)
            .ok_or_else(|| KanjiError::ModelLoad("KMTP offset overflow".into()))?;
        let total_len = weights_offset
            .checked_add(weights_bytes)
            .ok_or_else(|| KanjiError::ModelLoad("KMTP total len overflow".into()))?;

        if mmap.len() < total_len {
            return Err(KanjiError::ModelLoad(
                format!("truncated KMTP file: {} < {total_len}", mmap.len()).into(),
            ));
        }

        Ok(Self {
            mmap,
            n_heads,
            d_model,
            vocab_size,
            heads_offset,
            scales_offset,
            weights_offset,
        })
    }

    pub(crate) fn n_heads(&self) -> usize {
        self.n_heads
    }

    pub(crate) fn d_model(&self) -> usize {
        self.d_model
    }

    #[inline]
    fn f32_at(&self, byte_off: usize) -> f32 {
        f32::from_le_bytes([
            self.mmap[byte_off],
            self.mmap[byte_off + 1],
            self.mmap[byte_off + 2],
            self.mmap[byte_off + 3],
        ])
    }

    /// Predict up to `self.n_heads` draft tokens (`t+2, t+3, ...`) from the
    /// last hidden state `h` (length must equal `d_model`).
    pub(crate) fn predict_drafts(&self, h: &[f32]) -> Vec<LlamaToken> {
        if h.len() != self.d_model {
            return Vec::new();
        }
        let d = self.d_model;
        let head_stride = (d * d + d * 3) * 4;
        let mut h_k = vec![0.0f32; d];
        let mut q_h = vec![0i16; d];
        let mut drafts = Vec::with_capacity(self.n_heads);

        for k in 0..self.n_heads {
            let w_base = self.heads_offset + k * head_stride;
            let b_base = w_base + d * d * 4;
            let ln_w_base = b_base + d * 4;
            let ln_b_base = ln_w_base + d * 4;

            // MedusaResHead: ln(h + SiLU(fc(h)))
            let mut sum = 0.0f32;
            for (i, dst) in h_k.iter_mut().enumerate() {
                let row_off = w_base + i * d * 4;
                let mut acc = self.f32_at(b_base + i * 4);
                for (j, &hj) in h.iter().enumerate() {
                    acc += self.f32_at(row_off + j * 4) * hj;
                }
                let silu = acc / (1.0 + (-acc).exp());
                let val = h[i] + silu;
                *dst = val;
                sum += val;
            }
            let mean = sum / d as f32;
            let var = h_k.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / d as f32;
            let inv_std = 1.0 / (var + 1e-5).sqrt();
            let mut max_abs = 0.0f32;
            for (i, dst) in h_k.iter_mut().enumerate() {
                let norm = (*dst - mean) * inv_std;
                let val = norm * self.f32_at(ln_w_base + i * 4) + self.f32_at(ln_b_base + i * 4);
                *dst = val;
                let a = val.abs();
                if a > max_abs {
                    max_abs = a;
                }
            }

            if max_abs == 0.0 {
                drafts.push(LlamaToken(0));
                continue;
            }

            // Symmetric int8-range quantization of h_k into i16 for fast i32 dot products.
            let inv_scale = 127.0 / max_abs;
            for (dst, &v) in q_h.iter_mut().zip(&h_k) {
                *dst = (v * inv_scale).round().clamp(-127.0, 127.0) as i16;
            }

            // Argmax over shared int8-quantized lm_head
            let mut best_id = 0usize;
            let mut best_score = f32::NEG_INFINITY;
            let weights_all = &self.mmap[self.weights_offset..];
            for v in 0..self.vocab_size {
                let scale = self.f32_at(self.scales_offset + v * 4);
                let row = &weights_all[v * d..(v + 1) * d];
                let dot = dot_i8_i16(row, &q_h);
                let score = (dot as f32) * scale;
                if score > best_score {
                    best_score = score;
                    best_id = v;
                }
            }
            drafts.push(LlamaToken(best_id as i32));
        }

        drafts
    }
}

/// Auto-vectorizable dot product between raw signed bytes (`i8` stored as `u8`) and `i16`.
#[inline]
fn dot_i8_i16(a_bytes: &[u8], b: &[i16]) -> i32 {
    let mut sum0 = 0i32;
    let mut sum1 = 0i32;
    let mut sum2 = 0i32;
    let mut sum3 = 0i32;
    let chunks_a = a_bytes.chunks_exact(4);
    let chunks_b = b.chunks_exact(4);
    let rem_a = chunks_a.remainder();
    let rem_b = chunks_b.remainder();
    for (ca, cb) in chunks_a.zip(chunks_b) {
        sum0 += (ca[0] as i8 as i32) * (cb[0] as i32);
        sum1 += (ca[1] as i8 as i32) * (cb[1] as i32);
        sum2 += (ca[2] as i8 as i32) * (cb[2] as i32);
        sum3 += (ca[3] as i8 as i32) * (cb[3] as i32);
    }
    let mut total = (sum0 + sum1) + (sum2 + sum3);
    for (&x, &y) in rem_a.iter().zip(rem_b) {
        total += (x as i8 as i32) * (y as i32);
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn kmtp_roundtrip_and_predict_drafts() {
        let mut f = NamedTempFile::new().unwrap();
        let n_heads: u32 = 2;
        let d_model: u32 = 4;
        let vocab_size: u32 = 3;

        f.write_all(MAGIC).unwrap();
        for v in [VERSION, n_heads, d_model, vocab_size, 0u32] {
            f.write_all(&v.to_le_bytes()).unwrap();
        }
        // Head 0: zero fc + identity ln -> h_0 = LayerNorm([1, 0, 0, 0]) -> positive at idx 0
        for _ in 0..(d_model * d_model + d_model) {
            f.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        for _ in 0..d_model {
            f.write_all(&1.0f32.to_le_bytes()).unwrap();
        }
        for _ in 0..d_model {
            f.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        // Head 1: zero fc_w, fc_b [0, 5, 0, 0] + identity ln -> positive peak at idx 1
        for _ in 0..(d_model * d_model) {
            f.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        for b in [0.0f32, 5.0, 0.0, 0.0] {
            f.write_all(&b.to_le_bytes()).unwrap();
        }
        for _ in 0..d_model {
            f.write_all(&1.0f32.to_le_bytes()).unwrap();
        }
        for _ in 0..d_model {
            f.write_all(&0.0f32.to_le_bytes()).unwrap();
        }
        // lm_scales: [1.0, 1.0, 1.0]
        for s in [1.0f32, 1.0, 1.0] {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
        // lm_weights:
        //   row 0: [127, 0, 0, 0]  (wins for h_0)
        //   row 1: [0, 127, 0, 0]  (wins for h_1)
        //   row 2: [0, 0, 127, 0]
        let weights: [i8; 12] = [127, 0, 0, 0, 0, 127, 0, 0, 0, 0, 127, 0];
        let raw: Vec<u8> = weights.iter().map(|&x| x as u8).collect();
        f.write_all(&raw).unwrap();
        f.flush().unwrap();

        let mtp = MtpHeads::load(f.path()).unwrap();
        assert_eq!(mtp.n_heads(), 2);
        assert_eq!(mtp.d_model(), 4);

        let drafts = mtp.predict_drafts(&[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(drafts, vec![LlamaToken(0), LlamaToken(1)]);
    }
}
