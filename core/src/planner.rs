//! Decides how each changed part of the screen is sent.
//!
//! The planner mirrors what the client currently shows. For every frame it
//! picks, per segment: move existing content (scrolling), exact pixels, or
//! video. Segments sent as video are marked soft and replaced with exact
//! pixels once they stop changing.

use crate::segments::{digest, seg_bytes, to_runs, Hashes, Run, SEG};
use std::collections::HashMap;

/// A tile is sharpened once it has not needed video for this long.
const CALM_MS: u64 = 100;
/// Compressed size above which a 64x64 tile looks like a photo, not text.
const PHOTO_BYTES: usize = 3000;
/// Below this total, exact pixels are always cheap enough.
const SMALL_FRAME: usize = 32 * 1024;
/// Most exact pixels sent at once to sharpen, so new content never waits long.
const SHARPEN_BYTES: usize = 64 * 1024;
/// Fewest matching rows accepted as a scroll.
const MIN_SCROLL: u32 = 32;

pub struct Planner {
    pub w: usize,
    pub h: usize,
    cols: usize,
    tile_rows: usize,
    /// What the client shows; 0 means unknown.
    shown: Vec<u64>,
    shown_flat: Vec<bool>,
    soft: Vec<bool>,
    /// Per tile, one bit per recent frame that changed it.
    heat: Vec<u16>,
    /// When each tile was last sent as video.
    video_at: Vec<u64>,
}

#[derive(Default, Debug)]
pub struct Plan {
    pub dy: i16,
    pub moves: Vec<Run>,
    pub video: Vec<Run>,
    pub pixels: Vec<Run>,
    /// Changes were left out to stay within the budget; plan again soon.
    pub more: bool,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.video.is_empty() && self.pixels.is_empty()
    }
}

struct Tile {
    index: usize,
    segs: Vec<(usize, usize)>,
    cost: usize,
}

impl Planner {
    pub fn new(w: usize, h: usize) -> Self {
        let cols = w.div_ceil(SEG);
        let tile_rows = h.div_ceil(SEG);
        Self {
            w,
            h,
            cols,
            tile_rows,
            shown: vec![0; cols * h],
            shown_flat: vec![true; cols * h],
            soft: vec![false; cols * h],
            heat: vec![0; cols * tile_rows],
            video_at: vec![0; cols * tile_rows],
        }
    }

    /// Forgets what the client shows, so everything is sent again.
    pub fn reset(&mut self) {
        *self = Self::new(self.w, self.h);
    }

    pub fn has_soft(&self) -> bool {
        self.soft.contains(&true)
    }

    fn tile(&self, c: usize, y: usize) -> usize {
        c * self.tile_rows + y / SEG
    }

    fn find_scroll(&self, cur: &Hashes, changed: &[(usize, usize)]) -> i32 {
        let mut votes: HashMap<i32, u32> = HashMap::new();
        let mut index: HashMap<u64, i32> = HashMap::new();
        for group in changed.chunk_by(|a, b| a.0 == b.0) {
            if group.len() < MIN_SCROLL as usize {
                continue;
            }
            let base = group[0].0 * self.h;
            index.clear();
            for y in 0..self.h {
                if !self.shown_flat[base + y] {
                    // -1 marks a repeated segment, which cannot vote.
                    index.entry(self.shown[base + y]).and_modify(|v| *v = -1).or_insert(y as i32);
                }
            }
            for &(_, y) in group {
                if let Some(&from) = index.get(&cur.h[base + y]) {
                    if from >= 0 {
                        *votes.entry(y as i32 - from).or_default() += 1;
                    }
                }
            }
        }
        match votes.into_iter().max_by_key(|&(d, n)| (n, -d.abs())) {
            Some((d, n)) if n >= MIN_SCROLL => d,
            _ => 0,
        }
    }

    /// Groups sorted segments into tiles and measures their compressed size.
    fn tiles(&self, px: &[u8], segs: &[(usize, usize)], buf: &mut Vec<u8>) -> Vec<Tile> {
        segs.chunk_by(|a, b| a.0 == b.0 && a.1 / SEG == b.1 / SEG)
            .map(|g| {
                buf.clear();
                for &(c, y) in g {
                    push_rgb(px, self.w, c, y, buf);
                }
                Tile { index: self.tile(g[0].0, g[0].1), segs: g.to_vec(), cost: lz4_flex::block::compress(buf).len() }
            })
            .collect()
    }

    /// `budget` is how many bytes of exact pixels this frame may use before
    /// the costliest tiles go to video. Call `commit` once the plan is sent.
    pub fn plan(&mut self, px: &[u8], cur: &Hashes, budget: usize, now_ms: u64, new_frame: bool, can_video: bool) -> Plan {
        let h = self.h;
        let changed: Vec<(usize, usize)> = (0..self.cols * h)
            .filter(|&i| self.shown[i] != cur.h[i])
            .map(|i| (i / h, i % h))
            .collect();

        let dy = self.find_scroll(cur, &changed);
        let (mut moves, mut rest) = (Vec::new(), Vec::new());
        for (c, y) in changed {
            let src = y as i32 - dy;
            let hit = dy != 0 && (0..h as i32).contains(&src) && self.shown[c * h + src as usize] == cur.h[c * h + y];
            if hit {
                moves.push((c, y));
            } else {
                rest.push((c, y));
            }
        }

        let mut buf = Vec::new();
        let mut tiles = self.tiles(px, &rest, &mut buf);
        if new_frame {
            self.heat.iter_mut().for_each(|h| *h <<= 1);
            for t in &tiles {
                self.heat[t.index] |= 1;
            }
        }

        let mut total: usize = tiles.iter().map(|t| t.cost).sum();
        let mut video = Vec::new();
        if can_video && total > budget.min(SMALL_FRAME) {
            tiles.sort_by_key(|t| std::cmp::Reverse(t.cost));
            tiles.retain(|t| {
                let playing = t.cost > PHOTO_BYTES && (self.heat[t.index] & 0x3FF).count_ones() >= 6;
                if playing || total > budget {
                    total -= t.cost;
                    self.video_at[t.index] = now_ms;
                    video.extend_from_slice(&t.segs);
                    return false;
                }
                true
            });
        }
        let mut more = false;
        if !can_video && total > budget {
            // Without video, large changes go out in several smaller frames.
            total = 0;
            tiles.retain(|t| {
                let fits = total == 0 || total + t.cost <= budget;
                total += if fits { t.cost } else { 0 };
                more |= !fits;
                fits
            });
        }
        let mut pixels: Vec<(usize, usize)> = tiles.into_iter().flat_map(|t| t.segs).collect();

        // Use what is left of the budget to sharpen calm areas.
        let calm: Vec<(usize, usize)> = (0..self.cols * h)
            .filter(|&i| self.soft[i] && self.shown[i] == cur.h[i])
            .map(|i| (i / h, i % h))
            .filter(|&(c, y)| now_ms.saturating_sub(self.video_at[self.tile(c, y)]) >= CALM_MS)
            .collect();
        let budget = budget.min(SHARPEN_BYTES);
        for g in calm.chunk_by(|a, b| a.0 == b.0 && a.1 / SEG == b.1 / SEG) {
            if total >= budget {
                break;
            }
            let t = &self.tiles(px, g, &mut buf)[0];
            if total > 0 && total + t.cost > budget {
                break;
            }
            total += t.cost;
            pixels.extend_from_slice(g);
        }

        pixels.sort_unstable();
        video.sort_unstable();
        Plan { dy: dy as i16, moves: to_runs(moves), video: to_runs(video), pixels: to_runs(pixels), more }
    }

    /// Records that the client will show this plan. With `video_sent` false,
    /// the video part stays pending. Returns the screen digest when the
    /// client's picture is exact, otherwise 0.
    pub fn commit(&mut self, plan: &Plan, cur: &Hashes, video_sent: bool) -> u64 {
        let h = self.h;
        let old_soft = if plan.moves.is_empty() { Vec::new() } else { self.soft.clone() };
        let mut set = |runs: &[Run], soft: &dyn Fn(usize) -> bool| {
            for r in runs {
                for y in r.rows() {
                    let i = r.col as usize * h + y;
                    self.shown[i] = cur.h[i];
                    self.shown_flat[i] = cur.flat[i];
                    self.soft[i] = soft(i);
                }
            }
        };
        set(&plan.moves, &|i| old_soft[(i as i64 - plan.dy as i64) as usize]);
        if video_sent {
            set(&plan.video, &|_| true);
        }
        set(&plan.pixels, &|_| false);
        if self.has_soft() || self.shown != cur.h {
            0
        } else {
            digest(&cur.h)
        }
    }
}

fn push_rgb(px: &[u8], w: usize, c: usize, y: usize, out: &mut Vec<u8>) {
    for p in px[seg_bytes(w, c, y)].chunks_exact(4) {
        out.extend_from_slice(&p[..3]);
    }
}

/// Compresses the exact pixels of `runs`, in run order.
pub fn pack(px: &[u8], w: usize, runs: &[Run]) -> Vec<u8> {
    let mut raw = Vec::new();
    for r in runs {
        for y in r.rows() {
            push_rgb(px, w, r.col as usize, y, &mut raw);
        }
    }
    lz4_flex::block::compress(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segments::hash_frame;

    #[test]
    fn without_video_large_changes_are_split_and_finish() {
        let (w, h) = (640, 480);
        let mut s = 1u32;
        let px: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 24) as u8
            })
            .collect();
        let cur = hash_frame(&px, w, h);
        let mut p = Planner::new(w, h);
        let mut frames = 0;
        loop {
            let plan = p.plan(&px, &cur, 100_000, frames * 16, frames == 0, false);
            assert!(plan.video.is_empty() && !plan.pixels.is_empty());
            assert!(pack(&px, w, &plan.pixels).len() < 110_000);
            let digest = p.commit(&plan, &cur, false);
            frames += 1;
            assert_eq!(plan.more, digest == 0);
            if !plan.more {
                break;
            }
        }
        assert!((8..=12).contains(&frames), "{frames} frames");
    }
}
