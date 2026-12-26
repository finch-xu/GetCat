//! Exact nearest ranks with a fixed memory budget, even for duration-only runs.
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};

const LIMIT: usize = 64 * 1024;
type Stats = (f64, f64, f64, f64, f64, f64, f64);

#[derive(Default)]
pub(super) struct Samples {
    pending: Vec<f64>,
    file: Option<File>,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

impl Samples {
    pub(super) async fn append(&mut self, batch: &mut Vec<f64>) -> io::Result<()> {
        for ms in batch.drain(..) {
            debug_assert!(ms.is_finite() && !ms.is_sign_negative());
            if self.pending.len() == LIMIT {
                // Only one chunk may be in flight. Slow storage applies backpressure
                // to workers instead of building an unbounded queue of pending writes.
                let mut full = std::mem::take(self);
                *self = tokio::task::spawn_blocking(move || {
                    full.flush()?;
                    Ok::<_, io::Error>(full)
                })
                .await??;
            }
            self.pending.push(ms);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                self.min = f64::INFINITY;
                self.file.insert(tempfile::tempfile()?)
            }
        };
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        for ms in self.pending.drain(..) {
            writer.write_all(&ms.to_ne_bytes())?;
            self.min = self.min.min(ms);
            self.max = self.max.max(ms);
            self.sum += ms;
            self.count += 1;
        }
        writer.flush()
    }

    pub(super) fn finish(mut self) -> io::Result<Stats> {
        if self.file.is_none() {
            self.pending.sort_unstable_by(f64::total_cmp);
            return Ok(super::compute_latency_stats(&self.pending));
        }
        self.flush()?;
        drop(self.pending);
        let [p50, p90, p95, p99] = select_ranks(self.file.expect("spilled samples"), self.count)?;
        Ok((
            self.min,
            self.sum / self.count as f64,
            p50,
            p90,
            p95,
            p99,
            self.max,
        ))
    }
}

// Nonnegative finite f64s sort by their unsigned bits. Each sequential scan
// resolves one more byte of all four ranks without keeping the matching values.
fn select_ranks(mut file: File, count: u64) -> io::Result<[f64; 4]> {
    let mut ranks = [50, 90, 95, 99].map(|p| (count as u128 * p).div_ceil(100) as u64);
    let mut prefixes = [0u64; 4];
    let mut mask = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    for shift in (0..8).rev().map(|i| i * 8) {
        file.rewind()?;
        let mut bins = [[0u64; 256]; 4];
        let mut remaining = count;
        while remaining > 0 {
            let n = remaining.min((buf.len() / 8) as u64);
            let chunk = &mut buf[..n as usize * 8];
            file.read_exact(chunk)?;
            for &bytes in chunk.as_chunks::<8>().0 {
                let bits = u64::from_ne_bytes(bytes);
                let bucket = ((bits >> shift) & 255) as usize;
                for i in 0..4 {
                    if bits & mask == prefixes[i] {
                        bins[i][bucket] += 1;
                    }
                }
            }
            remaining -= n;
        }
        for i in 0..4 {
            for (bucket, &size) in bins[i].iter().enumerate() {
                if ranks[i] <= size {
                    prefixes[i] |= (bucket as u64) << shift;
                    break;
                }
                ranks[i] -= size;
            }
        }
        mask |= 255u64 << shift;
    }
    Ok(prefixes.map(f64::from_bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_run_keeps_exact_ranks_with_bounded_storage() {
        let mut samples = Samples::default();
        let mut reference = Vec::new();
        let mut batch = Vec::new();
        for i in 0..(LIMIT * 3 + 13) {
            let value = match i % 13 {
                0 => 0.0,
                1 => 1234567.0,
                _ => ((i * 7919) % 65537) as f64 / 1024.0,
            };
            batch.push(value);
            reference.push(value);
            if batch.len() == 512 {
                samples.append(&mut batch).await.unwrap();
                assert!(samples.pending.capacity() <= LIMIT);
                assert_eq!(samples.file.is_some(), i >= LIMIT);
            }
        }
        samples.append(&mut batch).await.unwrap();
        reference.sort_unstable_by(f64::total_cmp);
        assert_eq!(
            samples.finish().unwrap(),
            super::super::compute_latency_stats(&reference)
        );
    }

    #[tokio::test]
    async fn spilled_ranks_can_share_every_byte() {
        let mut samples = Samples::default();
        samples.append(&mut vec![0.0; LIMIT + 1]).await.unwrap();
        assert_eq!(
            samples.finish().unwrap(),
            (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn truncated_samples_are_not_reported_as_valid_ranks() {
        let file = tempfile::tempfile().unwrap();
        assert_eq!(
            select_ranks(file, 1).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
