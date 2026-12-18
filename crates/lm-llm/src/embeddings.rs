use std::collections::HashMap;

pub const EMBEDDING_DIM: usize = 128;

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Deterministic local hashed token + character-trigram embedding (04 §6.4 / FR-7.5).
/// Works 100% locally in `local-only` mode with zero network and zero external binaries.
pub fn embed_text(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0_f32; EMBEDDING_DIM];
    let lower = text.to_ascii_lowercase();

    for word in lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
    {
        let h = fnv1a(word.as_bytes());
        let idx = (h as usize) % EMBEDDING_DIM;
        let sign = if (h >> 63) == 0 { 1.0_f32 } else { -1.0_f32 };
        vec[idx] += sign * 2.0;

        let wb = word.as_bytes();
        if wb.len() >= 3 {
            for tri in wb.windows(3) {
                let th = fnv1a(tri);
                let tidx = (th as usize) % EMBEDDING_DIM;
                let tsign = if (th >> 63) == 0 { 1.0_f32 } else { -1.0_f32 };
                vec[tidx] += tsign * 0.5;
            }
        }
    }

    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut na = 0.0_f32;
    let mut nb = 0.0_f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom == 0.0 {
        0.0
    } else {
        dot / denom
    }
}

pub fn encode_embedding(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

pub fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) || bytes.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// 04 §6.4 Reciprocal Rank Fusion (`1 / (k + rank)`, typically `k = 60.0`) merging
/// FTS5 lexical hits and vector-similarity hits.
pub fn rrf_fuse(
    lexical_ids: &[i64],
    semantic_ranked: &[(i64, f32)],
    k: f64,
    limit: usize,
) -> Vec<(i64, f64)> {
    let effective_k = if k <= 0.0 { 60.0 } else { k };
    let mut scores: HashMap<i64, f64> = HashMap::new();

    for (rank, &id) in lexical_ids.iter().enumerate() {
        let contrib = 1.0 / (effective_k + (rank + 1) as f64);
        *scores.entry(id).or_insert(0.0) += contrib;
    }
    for (rank, &(id, sim)) in semantic_ranked.iter().enumerate() {
        if sim <= 0.0 {
            continue;
        }
        let contrib = 1.0 / (effective_k + (rank + 1) as f64);
        *scores.entry(id).or_insert(0.0) += contrib;
    }

    let mut out: Vec<(i64, f64)> = scores.into_iter().collect();
    out.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.cmp(&a.0))
    });
    out.truncate(limit);
    out
}
