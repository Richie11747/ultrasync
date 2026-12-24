//! Reads just enough of a GGUF header to estimate memory use.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read},
    path::Path,
};
use usync_planner::Model;

const MAX_KEYS: u64 = 100_000;
const MAX_STRING: u64 = 64 << 20;

enum Value {
    Number(u64),
    /// Sum of a numeric array, used for per-layer head counts.
    Sum(u64),
    Text(String),
    Other,
}

fn bytes<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b).context("the model file ends too early")?;
    Ok(b)
}
fn u32(r: &mut impl Read) -> Result<u32> {
    Ok(u32::from_le_bytes(bytes(r)?))
}
fn u64(r: &mut impl Read) -> Result<u64> {
    Ok(u64::from_le_bytes(bytes(r)?))
}
fn string(r: &mut impl Read) -> Result<String> {
    let n = u64(r)?;
    ensure!(n <= MAX_STRING, "damaged model header");
    let mut b = Vec::new();
    r.take(n).read_to_end(&mut b)?;
    ensure!(b.len() as u64 == n, "the model file ends too early");
    Ok(String::from_utf8_lossy(&b).into_owned())
}

fn value(r: &mut impl Read, kind: u32) -> Result<Value> {
    Ok(match kind {
        0 | 7 => Value::Number(bytes::<1>(r)?[0] as u64),
        2 => Value::Number(u16::from_le_bytes(bytes(r)?) as u64),
        4 => Value::Number(u32(r)? as u64),
        10 => Value::Number(u64(r)?),
        // Signed integers; negative counts make no sense and become zero.
        5 => Value::Number(i32::from_le_bytes(bytes(r)?).max(0) as u64),
        11 => Value::Number(i64::from_le_bytes(bytes(r)?).max(0) as u64),
        1 => bytes::<1>(r).map(|_| Value::Other)?,
        3 => bytes::<2>(r).map(|_| Value::Other)?,
        6 => bytes::<4>(r).map(|_| Value::Other)?,
        12 => bytes::<8>(r).map(|_| Value::Other)?,
        8 => Value::Text(string(r)?),
        9 => {
            let (kind, n) = (u32(r)?, u64(r)?);
            ensure!(kind != 9, "nested arrays are not supported");
            let mut sum = 0u64;
            for _ in 0..n {
                if let Value::Number(v) = value(r, kind)? {
                    sum = sum.saturating_add(v);
                }
            }
            Value::Sum(sum)
        }
        k => bail!("unknown value type {k} in the model header"),
    })
}

pub fn read(path: &Path) -> Result<Model> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut r = BufReader::with_capacity(1 << 20, file);
    header(&mut r, total_size(path)?).with_context(|| format!("reading {}", path.display()))
}

fn header(r: &mut impl Read, size: u64) -> Result<Model> {
    ensure!(&bytes::<4>(r)? == b"GGUF", "not a GGUF model");
    let version = u32(r)?;
    ensure!((2..=3).contains(&version), "unsupported GGUF version {version}");
    let _tensors = u64(r)?;
    let count = u64(r)?;
    ensure!(count <= MAX_KEYS, "damaged model header");
    let mut kv = HashMap::new();
    for _ in 0..count {
        let key = string(r)?;
        let kind = u32(r)?;
        kv.insert(key, value(r, kind)?);
    }
    let Some(Value::Text(arch)) = kv.get("general.architecture") else {
        bail!("the model does not name its architecture")
    };
    let get = |k: &str| kv.get(&format!("{arch}.{k}"));
    let num = |k: &str| match get(k) {
        Some(Value::Number(n)) => Some(*n),
        _ => None,
    };
    let layers = num("block_count").context("the model does not state its layer count")?;
    ensure!((1..=10_000).contains(&layers), "damaged model header");
    let heads = num("attention.head_count").unwrap_or(1).max(1);
    let head_size = num("embedding_length").unwrap_or(0) / heads;
    let key = num("attention.key_length").unwrap_or(head_size);
    let val = num("attention.value_length").unwrap_or(head_size);
    let kv_heads = match get("attention.head_count_kv") {
        Some(Value::Sum(all_layers)) => *all_layers,
        Some(Value::Number(n)) => n.saturating_mul(layers),
        _ => heads.saturating_mul(layers),
    };
    Ok(Model {
        bytes: size,
        layers: layers as u32,
        // 16-bit numbers. An upper bound for models with sliding windows.
        state_per_token: kv_heads.saturating_mul(key.saturating_add(val)).saturating_mul(2),
    })
}

/// Size of the model, including all parts of `name-00001-of-00003.gguf`.
fn total_size(path: &Path) -> Result<u64> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let parts = name
        .strip_suffix(".gguf")
        .and_then(|n| n.rsplit_once("-of-"))
        .and_then(|(rest, total)| Some((rest.strip_suffix("-00001")?, total, total.parse::<u32>().ok()?)));
    let Some((base, total, n)) = parts else {
        return Ok(path.metadata()?.len());
    };
    (1..=n)
        .map(|i| {
            let p = path.with_file_name(format!("{base}-{i:05}-of-{total}.gguf"));
            Ok(p.metadata().with_context(|| format!("missing part {}", p.display()))?.len())
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: &mut Vec<u8>, s: &str) {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    }

    fn sample() -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(6u64.to_le_bytes());
        text(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        text(&mut b, "x");
        text(&mut b, "tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        text(&mut b, "a");
        text(&mut b, "bc");
        for (k, v) in [("block_count", 28u32), ("attention.head_count_kv", 8), ("attention.key_length", 128), ("attention.value_length", 128)] {
            text(&mut b, &format!("x.{k}"));
            b.extend(4u32.to_le_bytes());
            b.extend(v.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_layers_and_state() {
        let m = header(&mut sample().as_slice(), 99).unwrap();
        assert_eq!((m.bytes, m.layers, m.state_per_token), (99, 28, 28 * 8 * 256 * 2));
    }

    #[test]
    fn truncated_or_foreign_files_are_errors() {
        let s = sample();
        for n in 0..s.len() {
            assert!(header(&mut &s[..n], 0).is_err(), "{n}");
        }
        assert!(header(&mut &b"PK\x03\x04aaaaaaaaaaaaaaaaaaaaaaaaaa"[..], 0).is_err());
    }
}
