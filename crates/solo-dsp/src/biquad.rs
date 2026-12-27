//! Second-order filters.

use std::f64::consts::PI;

const FS: f64 = 48_000.0;

/// Works in f64: narrow filters at low frequencies lose too much in f32.
#[derive(Clone, Copy)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { b: b.map(|v| v / a[0]), a: [a[1] / a[0], a[2] / a[0]], z: [0.0; 2] }
    }

    fn angle(f: f32, q: f32) -> (f64, f64) {
        let w = 2.0 * PI * f as f64 / FS;
        (w.cos(), w.sin() / (2.0 * q as f64))
    }

    pub fn highpass(f: f32, q: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        Self::new([(1.0 + c) / 2.0, -1.0 - c, (1.0 + c) / 2.0], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    pub fn bandpass(f: f32, q: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        Self::new([a, 0.0, -a], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    pub fn peak(f: f32, q: f32, gain_db: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        let g = 10f64.powf(gain_db as f64 / 40.0);
        Self::new([1.0 + a * g, -2.0 * c, 1.0 - a * g], [1.0 + a / g, -2.0 * c, 1.0 - a / g])
    }

    pub fn high_shelf(f: f32, q: f32, gain_db: f32) -> Self {
        let (c, a) = Self::angle(f, q);
        let g = 10f64.powf(gain_db as f64 / 40.0);
        let r = 2.0 * g.sqrt() * a;
        Self::new(
            [
                g * (g + 1.0 + (g - 1.0) * c + r),
                -2.0 * g * (g - 1.0 + (g + 1.0) * c),
                g * (g + 1.0 + (g - 1.0) * c - r),
            ],
            [g + 1.0 - (g - 1.0) * c + r, 2.0 * (g - 1.0 - (g + 1.0) * c), g + 1.0 - (g - 1.0) * c - r],
        )
    }

    /// Takes new coefficients but keeps the running state, to avoid clicks.
    pub fn retune(&mut self, to: Self) {
        self.b = to.b;
        self.a = to.a;
    }

    pub fn tick(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y as f32
    }

    pub fn run(&mut self, x: &mut [f32]) {
        for v in x {
            *v = self.tick(*v);
        }
    }
}
