//! Aspect-ratio fitting math (pure, unit-tested).

use crate::config::Fit;

/// Result of fitting a `src_w x src_h` image into a `dst_w x dst_h` target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// NDC rect: x0, y0 (top-left), x1, y1 (bottom-right). y up.
    pub ndc: [f32; 4],
    /// UV rect: u0, v0, u1, v1.
    pub uv: [f32; 4],
}

pub fn place(fit: Fit, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Placement {
    let full = Placement {
        ndc: [-1.0, 1.0, 1.0, -1.0],
        uv: [0.0, 0.0, 1.0, 1.0],
    };
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return full;
    }
    let sa = src_w as f64 / src_h as f64;
    let da = dst_w as f64 / dst_h as f64;
    match fit {
        Fit::Stretch => full,
        Fit::Cover => {
            if sa > da {
                // Source wider: crop left/right.
                let vis = da / sa;
                let u0 = ((1.0 - vis) / 2.0) as f32;
                Placement {
                    uv: [u0, 0.0, 1.0 - u0, 1.0],
                    ..full
                }
            } else {
                let vis = sa / da;
                let v0 = ((1.0 - vis) / 2.0) as f32;
                Placement {
                    uv: [0.0, v0, 1.0, 1.0 - v0],
                    ..full
                }
            }
        }
        Fit::Contain => {
            if sa > da {
                let h = (da / sa) as f32; // fraction of target height used
                Placement {
                    ndc: [-1.0, h, 1.0, -h],
                    ..full
                }
            } else {
                let w = (sa / da) as f32;
                Placement {
                    ndc: [-w, 1.0, w, -1.0],
                    ..full
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-4)
    }
    #[test]
    fn same_aspect_is_identity() {
        for f in [Fit::Cover, Fit::Contain, Fit::Stretch] {
            let p = place(f, 1920, 1080, 2560, 1440);
            assert!(close(p.uv, [0.0, 0.0, 1.0, 1.0]) && close(p.ndc, [-1.0, 1.0, 1.0, -1.0]));
        }
    }
    #[test]
    fn cover_landscape_on_portrait_crops_sides() {
        let p = place(Fit::Cover, 1920, 1080, 1080, 1920);
        let vis = (1080.0 / 1920.0) / (1920.0 / 1080.0);
        let u0 = (1.0 - vis) / 2.0;
        assert!(close(p.uv, [u0 as f32, 0.0, 1.0 - u0 as f32, 1.0]), "{p:?}");
    }
    #[test]
    fn contain_landscape_on_portrait_letterboxes() {
        let p = place(Fit::Contain, 1920, 1080, 1080, 1920);
        let h = ((1080.0 / 1920.0) / (1920.0 / 1080.0)) as f32;
        assert!(close(p.ndc, [-1.0, h, 1.0, -h]), "{p:?}");
    }
    #[test]
    fn cover_tall_on_wide_crops_top_bottom() {
        let p = place(Fit::Cover, 1000, 1000, 2000, 1000);
        assert!(close(p.uv, [0.0, 0.25, 1.0, 0.75]), "{p:?}");
    }
}
