//! Small raster toolkit: grayscale images, adaptive threshold, connected
//! components, thinning, distance transform, RNG. No dependencies.

#[derive(Clone, Debug)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    /// 0.0 = black ink, 1.0 = white paper.
    pub d: Vec<f32>,
}

impl Gray {
    pub fn new(w: usize, h: usize, fill: f32) -> Gray {
        Gray { w, h, d: vec![fill; w * h] }
    }
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.d[y * self.w + x]
    }
    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: f32) {
        self.d[y * self.w + x] = v;
    }
    #[inline]
    pub fn at(&self, x: isize, y: isize) -> f32 {
        let xx = x.clamp(0, self.w as isize - 1) as usize;
        let yy = y.clamp(0, self.h as isize - 1) as usize;
        self.d[yy * self.w + xx]
    }
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let x0 = x.floor();
        let y0 = y.floor();
        let fx = x - x0;
        let fy = y - y0;
        let (xi, yi) = (x0 as isize, y0 as isize);
        let a = self.at(xi, yi);
        let b = self.at(xi + 1, yi);
        let c = self.at(xi, yi + 1);
        let d = self.at(xi + 1, yi + 1);
        (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy
    }
    /// Binary PGM (P5, maxval 255).
    pub fn from_pgm(b: &[u8]) -> Option<Gray> {
        let mut i = 0;
        let mut tok: Vec<String> = Vec::new();
        while tok.len() < 4 && i < b.len() {
            while i < b.len() && (b[i] as char).is_whitespace() {
                i += 1;
            }
            if i < b.len() && b[i] == 35 {
                while i < b.len() && b[i] != 10 {
                    i += 1;
                }
                continue;
            }
            let s = i;
            while i < b.len() && !(b[i] as char).is_whitespace() {
                i += 1;
            }
            tok.push(std::str::from_utf8(&b[s..i]).ok()?.to_string());
        }
        if tok.len() < 4 || tok[0] != "P5" {
            return None;
        }
        let w: usize = tok[1].parse().ok()?;
        let h: usize = tok[2].parse().ok()?;
        let maxv: f32 = tok[3].parse().ok()?;
        i += 1;
        if b.len() < i + w * h {
            return None;
        }
        Some(Gray { w, h, d: b[i..i + w * h].iter().map(|&v| v as f32 / maxv).collect() })
    }
    pub fn to_pgm(&self) -> Vec<u8> {
        let mut o = format!("P5\n{} {}\n255\n", self.w, self.h).into_bytes();
        o.extend(self.d.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
        o
    }
    pub fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Gray {
        let x1 = x1.min(self.w);
        let y1 = y1.min(self.h);
        let (x0, y0) = (x0.min(x1), y0.min(y1));
        let mut g = Gray::new(x1 - x0, y1 - y0, 1.0);
        for y in y0..y1 {
            for x in x0..x1 {
                g.set(x - x0, y - y0, self.get(x, y));
            }
        }
        g
    }
    /// Box blur with radius `r` (edge-clamped), separable running sums.
    pub fn blur_box(&self, r: usize) -> Gray {
        if r == 0 || self.w == 0 || self.h == 0 {
            return self.clone();
        }
        let (w, h) = (self.w, self.h);
        let mut t = vec![0f32; w * h];
        let n = (2 * r + 1) as f32;
        let ri = r as isize;
        for y in 0..h {
            let row = &self.d[y * w..(y + 1) * w];
            let mut s = 0f32;
            for k in -ri..=ri {
                s += row[k.clamp(0, w as isize - 1) as usize];
            }
            for x in 0..w {
                t[y * w + x] = s / n;
                let add = (x as isize + ri + 1).clamp(0, w as isize - 1) as usize;
                let sub = (x as isize - ri).clamp(0, w as isize - 1) as usize;
                s += row[add] - row[sub];
            }
        }
        let mut o = vec![0f32; w * h];
        for x in 0..w {
            let mut s = 0f32;
            for k in -ri..=ri {
                s += t[(k.clamp(0, h as isize - 1) as usize) * w + x];
            }
            for y in 0..h {
                o[y * w + x] = s / n;
                let add = (y as isize + ri + 1).clamp(0, h as isize - 1) as usize;
                let sub = (y as isize - ri).clamp(0, h as isize - 1) as usize;
                s += t[add * w + x] - t[sub * w + x];
            }
        }
        Gray { w, h, d: o }
    }
}

#[derive(Clone, Debug)]
pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub d: Vec<bool>,
}

impl Mask {
    pub fn new(w: usize, h: usize) -> Mask {
        Mask { w, h, d: vec![false; w * h] }
    }
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.d[y * self.w + x]
    }
    #[inline]
    pub fn at(&self, x: isize, y: isize) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h && self.d[y as usize * self.w + x as usize]
    }
    pub fn count(&self) -> usize {
        self.d.iter().filter(|&&b| b).count()
    }
    pub fn dilate(&self, r: usize) -> Mask {
        let mut o = Mask::new(self.w, self.h);
        let r = r as isize;
        for y in 0..self.h as isize {
            for x in 0..self.w as isize {
                if self.at(x, y) {
                    for dy in -r..=r {
                        for dx in -r..=r {
                            let (xx, yy) = (x + dx, y + dy);
                            if xx >= 0 && yy >= 0 && (xx as usize) < self.w && (yy as usize) < self.h {
                                o.d[yy as usize * self.w + xx as usize] = true;
                            }
                        }
                    }
                }
            }
        }
        o
    }
}

/// Bradley-style adaptive threshold: ink where the pixel is darker than the
/// local mean by a margin, with a global guard so flat paper is never ink.
pub fn adaptive_threshold(g: &Gray, radius: usize, margin: f32) -> Mask {
    let mean = g.blur_box(radius);
    let mut v: Vec<f32> = g.d.clone();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let paper = if v.is_empty() { 1.0 } else { v[(v.len() * 3) / 4] };
    let mut m = Mask::new(g.w, g.h);
    for i in 0..g.d.len() {
        let p = g.d[i];
        m.d[i] = p < mean.d[i] - margin && p < paper - margin * 1.5;
    }
    m
}

#[derive(Clone, Copy, Debug)]
pub struct Comp {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize, // exclusive
    pub y1: usize, // exclusive
    pub area: usize,
}

pub fn components(m: &Mask) -> (Vec<u32>, Vec<Comp>) {
    let (w, h) = (m.w, m.h);
    let mut lab = vec![0u32; w * h];
    let mut comps: Vec<Comp> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if m.d[y * w + x] && lab[y * w + x] == 0 {
                let id = comps.len() as u32 + 1;
                let mut c = Comp { x0: x, y0: y, x1: x + 1, y1: y + 1, area: 0 };
                stack.push((x, y));
                lab[y * w + x] = id;
                while let Some((cx, cy)) = stack.pop() {
                    c.area += 1;
                    c.x0 = c.x0.min(cx);
                    c.y0 = c.y0.min(cy);
                    c.x1 = c.x1.max(cx + 1);
                    c.y1 = c.y1.max(cy + 1);
                    for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                            if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                                let k = ny as usize * w + nx as usize;
                                if m.d[k] && lab[k] == 0 {
                                    lab[k] = id;
                                    stack.push((nx as usize, ny as usize));
                                }
                            }
                        }
                    }
                }
                comps.push(c);
            }
        }
    }
    (lab, comps)
}

/// Zhang-Suen thinning.
pub fn thin(m: &Mask) -> Mask {
    let (w, h) = (m.w, m.h);
    let mut cur = m.clone();
    let nb = |m: &Mask, x: usize, y: usize| -> [bool; 8] {
        let (x, y) = (x as isize, y as isize);
        [m.at(x, y - 1), m.at(x + 1, y - 1), m.at(x + 1, y), m.at(x + 1, y + 1), m.at(x, y + 1), m.at(x - 1, y + 1), m.at(x - 1, y), m.at(x - 1, y - 1)]
    };
    loop {
        let mut changed = false;
        for step in 0..2 {
            let mut del = Vec::new();
            for y in 1..h.saturating_sub(1) {
                for x in 1..w.saturating_sub(1) {
                    if !cur.get(x, y) {
                        continue;
                    }
                    let p = nb(&cur, x, y);
                    let b = p.iter().filter(|&&v| v).count();
                    if !(2..=6).contains(&b) {
                        continue;
                    }
                    let mut a = 0;
                    for i in 0..8 {
                        if !p[i] && p[(i + 1) % 8] {
                            a += 1;
                        }
                    }
                    if a != 1 {
                        continue;
                    }
                    let (c1, c2) = if step == 0 { (p[0] && p[2] && p[4], p[2] && p[4] && p[6]) } else { (p[0] && p[2] && p[6], p[0] && p[4] && p[6]) };
                    if c1 || c2 {
                        continue;
                    }
                    del.push((x, y));
                }
            }
            if !del.is_empty() {
                changed = true;
                for (x, y) in del {
                    cur.d[y * w + x] = false;
                }
            }
        }
        if !changed {
            break;
        }
    }
    cur
}

/// Chamfer 3-4 distance to the nearest background pixel, in pixels.
pub fn distance(m: &Mask) -> Vec<f32> {
    let (w, h) = (m.w, m.h);
    const INF: i32 = 1 << 20;
    let mut d: Vec<i32> = m.d.iter().map(|&b| if b { INF } else { 0 }).collect();
    for y in 0..h {
        for x in 0..w {
            if d[y * w + x] == 0 {
                continue;
            }
            let mut v = d[y * w + x];
            if x > 0 {
                v = v.min(d[y * w + x - 1] + 3);
            }
            if y > 0 {
                v = v.min(d[(y - 1) * w + x] + 3);
                if x > 0 {
                    v = v.min(d[(y - 1) * w + x - 1] + 4);
                }
                if x + 1 < w {
                    v = v.min(d[(y - 1) * w + x + 1] + 4);
                }
            }
            d[y * w + x] = v;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let mut v = d[y * w + x];
            if x + 1 < w {
                v = v.min(d[y * w + x + 1] + 3);
            }
            if y + 1 < h {
                v = v.min(d[(y + 1) * w + x] + 3);
                if x + 1 < w {
                    v = v.min(d[(y + 1) * w + x + 1] + 4);
                }
                if x > 0 {
                    v = v.min(d[(y + 1) * w + x - 1] + 4);
                }
            }
            d[y * w + x] = v;
        }
    }
    d.iter().map(|&v| if v >= INF { 0.0 } else { v as f32 / 3.0 }).collect()
}

/// Small deterministic RNG (xorshift64*), so synthesis is reproducible from a
/// seed and needs no dependency.
#[derive(Clone)]
pub struct Rng(pub u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    /// Uniform [0,1).
    pub fn f(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / (1u64 << 24) as f32
    }
    /// Approximately N(0,1) (sum of four uniforms).
    pub fn n(&mut self) -> f32 {
        (self.f() + self.f() + self.f() + self.f() - 2.0) * 1.732
    }
}
