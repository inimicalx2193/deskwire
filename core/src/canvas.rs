//! The client's copy of the screen.

use crate::{
    segments::{digest, hash_frame, seg_bytes, Run, SEG},
    wire::{bad, Frame, Result},
};

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    /// Tightly packed BGRA.
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![0; w * h * 4] }
    }

    fn check(&self, runs: &[Run]) -> Result<()> {
        let ok = |r: &Run| (r.col as usize) < self.w.div_ceil(SEG) && r.rows().end <= self.h;
        if runs.iter().all(ok) { Ok(()) } else { Err(bad("run outside the screen")) }
    }

    /// Applies a frame. `video` is the decoded BGRA picture, needed whenever
    /// the frame has video runs.
    pub fn apply(&mut self, f: &Frame, video: Option<&[u8]>) -> Result<()> {
        for runs in [&f.moves, &f.video, &f.pixels] {
            self.check(runs)?;
        }
        self.shift(&f.moves, f.dy as i64)?;

        if !f.video.is_empty() {
            let v = video.filter(|v| v.len() >= self.px.len()).ok_or_else(|| bad("video picture missing"))?;
            for r in &f.video {
                for y in r.rows() {
                    let b = seg_bytes(self.w, r.col as usize, y);
                    self.px[b.clone()].copy_from_slice(&v[b]);
                }
            }
        }

        let size = f.pixels.iter().map(|r| seg_bytes(self.w, r.col as usize, 0).len() / 4 * 3 * r.len as usize).sum();
        if size > 0 {
            let raw = lz4_flex::block::decompress(&f.data, size).map_err(|_| bad("damaged pixel data"))?;
            if raw.len() != size {
                return Err(bad("wrong amount of pixel data"));
            }
            let mut src = raw.chunks_exact(3);
            for r in &f.pixels {
                for y in r.rows() {
                    for (d, s) in self.px[seg_bytes(self.w, r.col as usize, y)].chunks_exact_mut(4).zip(&mut src) {
                        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
                    }
                }
            }
        }
        Ok(())
    }

    /// Moves segments by dy rows, ordered so no source is overwritten early.
    fn shift(&mut self, moves: &[Run], dy: i64) -> Result<()> {
        let mut one = |r: &Run, y: usize| {
            let src = y as i64 - dy;
            if !(0..self.h as i64).contains(&src) {
                return Err(bad("move from outside the screen"));
            }
            let to = seg_bytes(self.w, r.col as usize, y).start;
            self.px.copy_within(seg_bytes(self.w, r.col as usize, src as usize), to);
            Ok(())
        };
        if dy > 0 {
            for r in moves.iter().rev() {
                r.rows().rev().try_for_each(|y| one(r, y))?;
            }
        } else {
            for r in moves {
                r.rows().try_for_each(|y| one(r, y))?;
            }
        }
        Ok(())
    }

    pub fn digest(&self) -> u64 {
        digest(&hash_frame(&self.px, self.w, self.h).h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        planner::{pack, Planner},
        segments::Hashes,
    };

    const W: usize = 300; // deliberately not a multiple of SEG
    const H: usize = 260;

    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as usize
        }
    }

    fn fill(px: &mut [u8], r: &mut Rng, x: usize, y: usize, w: usize, h: usize, photo: bool) {
        let flat = r.next() as u8;
        for yy in y..(y + h).min(H) {
            for xx in x..(x + w).min(W) {
                let v = if photo { r.next() as u8 } else { flat };
                px[(yy * W + xx) * 4..][..4].copy_from_slice(&[v, v ^ 9, v ^ 77, 0]);
            }
        }
    }

    fn step(p: &mut Planner, c: &mut Canvas, px: &[u8], budget: usize, now: u64, video_ok: bool) -> (Frame, Hashes) {
        let cur = hash_frame(px, W, H);
        let plan = p.plan(px, &cur, budget, now, true, true);
        let digest = p.commit(&plan, &cur, video_ok);
        let f = Frame {
            digest,
            dy: plan.dy,
            data: pack(px, W, &plan.pixels),
            moves: plan.moves,
            video: if video_ok { plan.video } else { vec![] },
            pixels: plan.pixels,
            ..Default::default()
        };
        // Stands in for lossy video: every pixel is slightly wrong.
        let lossy: Vec<u8> = px.iter().map(|v| v ^ 1).collect();
        c.apply(&f, Some(&lossy)).unwrap();
        (f, cur)
    }

    /// Random edits, photos and scrolls, with a tight budget and occasional
    /// encoder failures. The client must always end up exact.
    #[test]
    fn client_always_converges_to_the_exact_screen() {
        for seed in 1..=12u32 {
            let mut r = Rng(seed * 7919);
            let (mut p, mut c) = (Planner::new(W, H), Canvas::new(W, H));
            let mut px = vec![0u8; W * H * 4];
            let (mut now, mut used_video, mut used_move) = (0, false, false);
            fill(&mut px, &mut r, 0, 0, W, H, true);
            for _ in 0..150 {
                now += 16;
                match r.next() % 4 {
                    0 => {
                        let n = 1 + r.next() % 60;
                        if r.next() % 2 == 0 {
                            px.copy_within(n * W * 4.., 0);
                            fill(&mut px, &mut r, 0, H - n, W, n, true);
                        } else {
                            px.copy_within(..(H - n) * W * 4, n * W * 4);
                            fill(&mut px, &mut r, 0, 0, W, n, true);
                        }
                    }
                    1 => {
                        let (x, y) = (r.next() % W, r.next() % H);
                        fill(&mut px, &mut r, x, y, 90, 70, true);
                    }
                    2 => {
                        let (x, y) = (r.next() % W, r.next() % H);
                        fill(&mut px, &mut r, x, y, 9, 14, false);
                    }
                    _ => {}
                }
                let ok = r.next() % 10 != 0;
                let (f, _) = step(&mut p, &mut c, &px, 20_000, now, ok);
                used_video |= !f.video.is_empty();
                used_move |= !f.moves.is_empty();
                if f.digest != 0 {
                    assert_eq!(c.digest(), f.digest, "seed {seed}");
                }
            }
            assert!(used_video && used_move, "seed {seed} did not cover every path");
            let mut last = 0;
            for _ in 0..80 {
                now += 50;
                last = step(&mut p, &mut c, &px, 20_000, now, true).0.digest;
                if last != 0 {
                    break;
                }
            }
            assert_ne!(last, 0, "seed {seed} never became exact");
            for (a, b) in c.px.chunks_exact(4).zip(px.chunks_exact(4)) {
                assert_eq!(a[..3], b[..3]);
            }
        }
    }

    #[test]
    fn unchanged_screen_sends_nothing() {
        let (mut p, mut c) = (Planner::new(W, H), Canvas::new(W, H));
        let px = vec![7u8; W * H * 4];
        step(&mut p, &mut c, &px, 1 << 20, 0, true);
        let cur = hash_frame(&px, W, H);
        assert!(p.plan(&px, &cur, 1 << 20, 500, true, true).is_empty());
    }

    #[test]
    fn hostile_frames_are_rejected() {
        let mut c = Canvas::new(W, H);
        let run = |col, y, len| vec![Run { col, y, len }];
        for f in [
            Frame { pixels: run(200, 0, 1), ..Default::default() },
            Frame { pixels: run(0, 0, 9999), ..Default::default() },
            Frame { pixels: run(0, 0, 1), data: vec![1, 2, 3], ..Default::default() },
            Frame { moves: run(0, 0, 1), dy: 5, ..Default::default() },
            Frame { video: run(0, 0, 1), ..Default::default() },
        ] {
            assert!(c.apply(&f, None).is_err());
        }
    }
}
