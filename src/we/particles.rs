//! Wallpaper Engine particle systems (`particles/*.json`): parsing, CPU simulation and a
//! batched GPU renderer (one dynamic vertex buffer per system, one draw call).
//!
//! Supported (covers every emitter/initializer/operator seen in the local library):
//!  * emitters: `sphererandom`, `boxrandom` (rate, duration, origin, directions, distance, speed)
//!  * initializers: `lifetimerandom`, `sizerandom`, `colorrandom`, `alpharandom`, `velocityrandom`,
//!    `rotationrandom`, `angularvelocityrandom`, `turbulentvelocityrandom`
//!  * operators: `movement`, `angularmovement`, `alphafade`, `alphachange`, `sizechange`,
//!    `colorchange`, `oscillatealpha`, `oscillatesize`, `oscillateposition`, `turbulence`,
//!    `vortex`, `controlpointattract` (control points with flag 1 follow the mouse)
//!  * renderers: `sprite`, `spritetrail`/`ropetrail`/`rope` (velocity-stretched sprites)
//!  * children: `static`, `eventfollow`, `eventspawn`, `eventdeath` (approximations, see docs)
//!  * `instanceoverride`: rate, count, size, speed, alpha, lifetime, color, colorn, brightness
//! Simulation runs in the particle object's local space (pixels, y up); the renderer applies
//! the object's world transform. Unknown blocks are reported once and ignored.

use super::scene::{f32_of, vecn};
use serde_json::{Map, Value};

// ---------------------------------------------------------------- random

#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next_u32(&mut self) -> u32 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }
    /// Uniform in [0, 1).
    pub fn f(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }
    pub fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.f()
    }
}

/// Stable per-particle random in [0,1) for operator `k` (no per-particle storage needed).
pub fn hash01(seed: u32, k: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9) ^ k.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

// ---------------------------------------------------------------- description

type V3 = [f32; 3];

fn f(o: &Value, k: &str, d: f32) -> f32 {
    o.get(k).and_then(f32_of).unwrap_or(d)
}
fn v3(o: &Value, k: &str, d: V3) -> V3 {
    match o.get(k).map(super::scene::val) {
        None | Some(Value::Null) => d,
        // A scalar means "the same on every axis" for vector fields.
        Some(Value::Number(n)) => {
            let x = n.as_f64().unwrap_or(0.0) as f32;
            [x, x, x]
        }
        Some(v) => vecn(Some(v), d),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EmitterKind {
    Sphere { dmin: f32, dmax: f32 },
    Box { dmin: V3, dmax: V3 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Emitter {
    pub kind: EmitterKind,
    pub origin: V3,
    pub directions: V3,
    pub speed: (f32, f32),
    pub rate: f32,
    /// Seconds to emit for (0 = forever).
    pub duration: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Init {
    Lifetime { min: f32, max: f32, exp: f32 },
    Size { min: f32, max: f32, exp: f32 },
    Color { min: V3, max: V3 },
    Alpha { min: f32, max: f32 },
    Velocity { min: V3, max: V3, exp: f32 },
    Rotation { min: V3, max: V3 },
    AngularVelocity { min: V3, max: V3 },
    TurbulentVelocity { smin: f32, smax: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Osc {
    pub fmin: f32,
    pub fmax: f32,
    pub smin: f32,
    pub smax: f32,
    pub pmin: f32,
    pub pmax: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Movement {
        gravity: V3,
        drag: f32,
    },
    AngularMovement {
        force: V3,
        drag: f32,
    },
    AlphaFade {
        fade_in: f32,
        fade_out: f32,
    },
    AlphaChange {
        t0: f32,
        t1: f32,
        v0: f32,
        v1: f32,
    },
    SizeChange {
        t0: f32,
        t1: f32,
        v0: f32,
        v1: f32,
    },
    ColorChange {
        t0: f32,
        t1: f32,
        v0: V3,
        v1: V3,
    },
    OscAlpha(Osc),
    OscSize(Osc),
    OscPosition {
        osc: Osc,
        mask: V3,
    },
    Turbulence {
        smin: f32,
        smax: f32,
        scale: f32,
        timescale: f32,
        mask: V3,
    },
    Vortex {
        cp: usize,
        axis: V3,
        offset: V3,
        dinner: f32,
        douter: f32,
        sinner: f32,
        souter: f32,
    },
    Attract {
        cp: usize,
        origin: V3,
        scale: f32,
        threshold: f32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Renderer {
    Sprite,
    /// Sprite stretched along velocity: length = |v| * length, clamped to [min, max].
    Trail {
        length: f32,
        min: f32,
        max: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Animation {
    /// Sprite-sheet frames spread over each particle's lifetime.
    Lifetime,
    /// Sprite-sheet plays at its own frame rate × sequencemultiplier.
    Sequence,
    /// A random fixed frame per particle.
    RandomFrame,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChildKind {
    Static,
    EventFollow,
    EventSpawn,
    EventDeath,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Child {
    pub kind: ChildKind,
    pub desc: Box<SystemDesc>,
    pub origin: V3,
    pub maxcount: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ControlPoint {
    pub id: usize,
    pub follow_mouse: bool,
    pub offset: V3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemDesc {
    pub maxcount: u32,
    pub starttime: f32,
    pub emitters: Vec<Emitter>,
    pub inits: Vec<Init>,
    pub ops: Vec<Op>,
    pub renderer: Renderer,
    pub material: Option<String>,
    pub animation: Animation,
    pub sequence_multiplier: f32,
    pub control_points: Vec<ControlPoint>,
    pub children: Vec<Child>,
    /// `flags & 4`: particles live in 3D and are drawn through the scene's perspective camera.
    pub perspective: bool,
    /// Blocks we don't implement (reported once).
    pub unsupported: Vec<String>,
}

/// Hard caps: keep a single preset from turning into a CPU/GPU hog.
pub const MAX_PER_SYSTEM: u32 = 8000;
pub const MAX_CHILD_DEPTH: u32 = 3;

fn osc(o: &Value, fd: (f32, f32), sd: (f32, f32)) -> Osc {
    Osc {
        fmin: f(o, "frequencymin", fd.0),
        fmax: f(o, "frequencymax", fd.1),
        smin: f(o, "scalemin", sd.0),
        smax: f(o, "scalemax", sd.1),
        pmin: f(o, "phasemin", 0.0),
        pmax: f(o, "phasemax", std::f32::consts::TAU),
    }
}

pub fn parse_system(
    v: &Value,
    load: &dyn Fn(&str) -> Option<Value>,
    depth: u32,
) -> Result<SystemDesc, String> {
    let arr = |k: &str| {
        v.get(k)
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let mut unsupported = Vec::new();
    let mut emitters = Vec::new();
    for e in arr("emitter") {
        let name = e.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let kind = match name {
            "sphererandom" => EmitterKind::Sphere {
                dmin: f(&e, "distancemin", 0.0),
                dmax: f(&e, "distancemax", 256.0),
            },
            "boxrandom" => EmitterKind::Box {
                dmin: v3(&e, "distancemin", [0.0; 3]),
                dmax: v3(&e, "distancemax", [256.0, 256.0, 0.0]),
            },
            o => {
                unsupported.push(format!("emitter {o}"));
                continue;
            }
        };
        emitters.push(Emitter {
            kind,
            origin: v3(&e, "origin", [0.0; 3]),
            directions: v3(&e, "directions", [1.0, 1.0, 0.0]),
            speed: (f(&e, "speedmin", 0.0), f(&e, "speedmax", 0.0)),
            // Audio-driven emitters (`audioprocessingmode` != 0) only fire on loud audio. LiteWall has
            // no audio capture yet, which is what WE shows with silence: nothing.
            rate: if f(&e, "audioprocessingmode", 0.0) != 0.0 {
                0.0
            } else {
                f(&e, "rate", 5.0).max(0.0)
            },
            duration: f(&e, "duration", 0.0).max(0.0),
        });
    }
    let mut inits = Vec::new();
    for i in arr("initializer") {
        let name = i.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let init = match name {
            "lifetimerandom" => Init::Lifetime {
                min: f(&i, "min", 1.0),
                max: f(&i, "max", 1.0),
                exp: f(&i, "exponent", 1.0),
            },
            "sizerandom" => Init::Size {
                min: f(&i, "min", 0.0),
                max: f(&i, "max", 20.0),
                exp: f(&i, "exponent", 1.0),
            },
            "colorrandom" => Init::Color {
                min: v3(&i, "min", [0.0; 3]),
                max: v3(&i, "max", [255.0; 3]),
            },
            "alpharandom" => Init::Alpha {
                min: f(&i, "min", 0.05),
                max: f(&i, "max", 1.0),
            },
            "velocityrandom" => Init::Velocity {
                min: v3(&i, "min", [-32.0, -32.0, 0.0]),
                max: v3(&i, "max", [32.0, 32.0, 0.0]),
                exp: f(&i, "exponent", 1.0),
            },
            "rotationrandom" => {
                let (a, b) = (
                    v3(&i, "min", [0.0; 3]),
                    v3(&i, "max", [0.0, 0.0, std::f32::consts::TAU]),
                );
                Init::Rotation { min: a, max: b }
            }
            "angularvelocityrandom" => Init::AngularVelocity {
                min: v3(&i, "min", [0.0, 0.0, -5.0]),
                max: v3(&i, "max", [0.0, 0.0, 5.0]),
            },
            "turbulentvelocityrandom" => Init::TurbulentVelocity {
                smin: f(&i, "speedmin", 100.0),
                smax: f(&i, "speedmax", 250.0),
            },
            o => {
                unsupported.push(format!("initializer {o}"));
                continue;
            }
        };
        inits.push(init);
    }
    let mut ops = Vec::new();
    for o in arr("operator") {
        let name = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let op = match name {
            "movement" => Op::Movement {
                gravity: v3(&o, "gravity", [0.0; 3]),
                drag: f(&o, "drag", 0.0),
            },
            "angularmovement" => Op::AngularMovement {
                force: v3(&o, "force", [0.0; 3]),
                drag: f(&o, "drag", 0.0),
            },
            "alphafade" => Op::AlphaFade {
                fade_in: f(&o, "fadeintime", 0.5),
                fade_out: f(&o, "fadeouttime", 0.5),
            },
            "alphachange" => Op::AlphaChange {
                t0: f(&o, "starttime", 0.0),
                t1: f(&o, "endtime", 1.0),
                v0: f(&o, "startvalue", 1.0),
                v1: f(&o, "endvalue", 0.0),
            },
            "sizechange" => Op::SizeChange {
                t0: f(&o, "starttime", 0.0),
                t1: f(&o, "endtime", 1.0),
                v0: f(&o, "startvalue", 1.0),
                v1: f(&o, "endvalue", 0.0),
            },
            "colorchange" => Op::ColorChange {
                t0: f(&o, "starttime", 0.0),
                t1: f(&o, "endtime", 1.0),
                v0: v3(&o, "startvalue", [1.0; 3]),
                v1: v3(&o, "endvalue", [1.0; 3]),
            },
            "oscillatealpha" => Op::OscAlpha(osc(&o, (0.0, 10.0), (0.0, 1.0))),
            "oscillatesize" => Op::OscSize(osc(&o, (0.0, 10.0), (0.8, 1.2))),
            "oscillateposition" => Op::OscPosition {
                osc: osc(&o, (0.0, 5.0), (0.0, 1.0)),
                mask: v3(&o, "mask", [1.0, 1.0, 0.0]),
            },
            "turbulence" => Op::Turbulence {
                smin: f(&o, "speedmin", 500.0),
                smax: f(&o, "speedmax", 1000.0),
                scale: f(&o, "scale", 0.005),
                timescale: f(&o, "timescale", 1.0),
                mask: v3(&o, "mask", [1.0, 1.0, 0.0]),
            },
            "vortex" => Op::Vortex {
                cp: f(&o, "controlpoint", 0.0) as usize,
                axis: v3(&o, "axis", [0.0, 0.0, 1.0]),
                offset: v3(&o, "offset", [0.0; 3]),
                dinner: f(&o, "distanceinner", 500.0),
                douter: f(&o, "distanceouter", 650.0),
                sinner: f(&o, "speedinner", 2500.0),
                souter: f(&o, "speedouter", 0.0),
            },
            "controlpointattract" => Op::Attract {
                cp: f(&o, "controlpoint", 0.0) as usize,
                origin: v3(&o, "origin", [0.0; 3]),
                scale: f(&o, "scale", 1.0),
                threshold: f(&o, "threshold", 100.0),
            },
            o2 => {
                unsupported.push(format!("operator {o2}"));
                continue;
            }
        };
        ops.push(op);
    }
    let renderer = match arr("renderer").first() {
        Some(r) => match r.get("name").and_then(|n| n.as_str()).unwrap_or("sprite") {
            "sprite" => Renderer::Sprite,
            "spritetrail" | "ropetrail" | "rope" => Renderer::Trail {
                length: f(r, "length", 0.05),
                min: f(r, "minlength", 0.0),
                max: f(r, "maxlength", 10000.0),
            },
            o => {
                unsupported.push(format!("renderer {o}"));
                Renderer::Sprite
            }
        },
        None => Renderer::Sprite,
    };
    let animation = match v.get("animationmode").and_then(|a| a.as_str()) {
        Some("sequence") => Animation::Sequence,
        Some("randomframe") => Animation::RandomFrame,
        _ => Animation::Lifetime,
    };
    let control_points = arr("controlpoint")
        .iter()
        .map(|c| ControlPoint {
            id: f(c, "id", 0.0) as usize,
            follow_mouse: (f(c, "flags", 0.0) as u32) & 1 != 0,
            offset: v3(c, "offset", [0.0; 3]),
        })
        .collect();
    let mut children = Vec::new();
    if depth < MAX_CHILD_DEPTH {
        for c in arr("children") {
            let Some(name) = c.get("name").and_then(|n| n.as_str()) else {
                continue;
            };
            let kind = match c.get("type").and_then(|t| t.as_str()).unwrap_or("static") {
                "eventfollow" => ChildKind::EventFollow,
                "eventspawn" => ChildKind::EventSpawn,
                "eventdeath" => ChildKind::EventDeath,
                _ => ChildKind::Static,
            };
            match load(name).map(|cv| parse_system(&cv, load, depth + 1)) {
                Some(Ok(d)) => children.push(Child {
                    kind,
                    desc: Box::new(d),
                    origin: v3(&c, "origin", [0.0; 3]),
                    maxcount: c.get("maxcount").and_then(f32_of).map(|m| m as u32),
                }),
                Some(Err(e)) => unsupported.push(format!("child {name}: {e}")),
                None => unsupported.push(format!("child {name}: missing")),
            }
        }
    }
    if emitters.is_empty() && children.is_empty() {
        return Err("particle system has no supported emitter".into());
    }
    Ok(SystemDesc {
        maxcount: (f(v, "maxcount", 100.0).max(0.0) as u32).min(MAX_PER_SYSTEM),
        starttime: f(v, "starttime", 0.0).max(0.0),
        emitters,
        inits,
        ops,
        renderer,
        material: v.get("material").and_then(|m| m.as_str()).map(String::from),
        animation,
        sequence_multiplier: f(v, "sequencemultiplier", 1.0),
        control_points,
        children,
        perspective: (f(v, "flags", 0.0) as u32) & 4 != 0,
        unsupported,
    })
}

/// Instance overrides from the scene object (`instanceoverride`). Multipliers default to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Overrides {
    pub rate: f32,
    pub count: f32,
    pub size: f32,
    pub speed: f32,
    pub alpha: f32,
    pub lifetime: f32,
    pub color: V3,
}

impl Default for Overrides {
    fn default() -> Self {
        Overrides {
            rate: 1.0,
            count: 1.0,
            size: 1.0,
            speed: 1.0,
            alpha: 1.0,
            lifetime: 1.0,
            color: [1.0; 3],
        }
    }
}

impl Overrides {
    pub fn parse(m: &Map<String, Value>) -> Overrides {
        let v = Value::Object(m.clone());
        let mut o = Overrides {
            rate: f(&v, "rate", 1.0).max(0.0),
            count: f(&v, "count", 1.0).max(0.0),
            size: f(&v, "size", 1.0).max(0.0),
            speed: f(&v, "speed", 1.0),
            alpha: f(&v, "alpha", 1.0).clamp(0.0, 1.0),
            lifetime: f(&v, "lifetime", 1.0).max(0.0),
            color: [1.0; 3],
        };
        if m.contains_key("colorn") {
            o.color = v3(&v, "colorn", [1.0; 3]);
        } else if m.contains_key("color") {
            let c = v3(&v, "color", [255.0; 3]);
            // "color" is 0..255 unless all components are already <= 1.
            o.color = if c.iter().all(|x| *x <= 1.0) {
                c
            } else {
                [c[0] / 255.0, c[1] / 255.0, c[2] / 255.0]
            };
        }
        let b = f(&v, "brightness", 1.0);
        o.color = [o.color[0] * b, o.color[1] * b, o.color[2] * b];
        o
    }
}

// ---------------------------------------------------------------- simulation

#[derive(Clone, Debug, PartialEq)]
pub struct Particle {
    pub pos: V3,
    pub vel: V3,
    pub age: f32,
    pub life: f32,
    pub size0: f32,
    pub size: f32,
    pub rot: V3,
    pub angvel: V3,
    pub color0: V3,
    pub color: V3,
    pub alpha0: f32,
    pub alpha: f32,
    pub seed: u32,
    /// Previous oscillateposition displacement (applied differentially).
    pub osc_prev: V3,
}

pub struct Sim {
    pub desc: SystemDesc,
    ov: Overrides,
    pub particles: Vec<Particle>,
    accum: Vec<f32>,
    pub time: f32,
    rng: Rng,
    max: usize,
    children: Vec<(ChildKind, V3, Sim)>,
    /// Positions of particles spawned / died during the last step (for event children).
    spawned: Vec<V3>,
    died: Vec<V3>,
}

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn len(a: V3) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn lerp3(a: V3, b: V3, t: f32) -> V3 {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
    ]
}
/// Fraction of [t0, t1] passed at `x` (clamped).
fn ramp(x: f32, t0: f32, t1: f32) -> f32 {
    if t1 <= t0 {
        return if x >= t1 { 1.0 } else { 0.0 };
    }
    ((x - t0) / (t1 - t0)).clamp(0.0, 1.0)
}

/// Divergence-free pseudo-noise velocity field (curl of a sum of sines).
pub fn curl_noise(x: f32, y: f32, t: f32) -> (f32, f32) {
    // psi = sin(1.3x + t) cos(1.7y - 0.7t) + 0.5 sin(2.9x - 1.1t + 1.3) sin(3.1y + 0.9t)
    let (a, b) = (1.3 * x + t, 1.7 * y - 0.7 * t);
    let (c, d) = (2.9 * x - 1.1 * t + 1.3, 3.1 * y + 0.9 * t);
    let dpsi_dx = 1.3 * a.cos() * b.cos() + 0.5 * 2.9 * c.cos() * d.sin();
    let dpsi_dy = -1.7 * a.sin() * b.sin() + 0.5 * 3.1 * c.sin() * d.cos();
    (dpsi_dy, -dpsi_dx)
}

impl Sim {
    pub fn new(desc: SystemDesc, ov: Overrides, seed: u64) -> Sim {
        let max = ((desc.maxcount as f32 * ov.count).round() as u32).min(MAX_PER_SYSTEM) as usize;
        let accum = vec![0.0; desc.emitters.len()];
        let children = desc
            .children
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut d = (*c.desc).clone();
                if let Some(m) = c.maxcount {
                    d.maxcount = m.min(MAX_PER_SYSTEM);
                }
                (
                    c.kind,
                    c.origin,
                    Sim::new(d, ov.clone(), seed.wrapping_add(1 + i as u64)),
                )
            })
            .collect();
        Sim {
            desc,
            ov,
            particles: Vec::with_capacity(max.min(1024)),
            accum,
            time: 0.0,
            rng: Rng::new(seed),
            max,
            children,
            spawned: vec![],
            died: vec![],
        }
    }

    pub fn total_count(&self) -> usize {
        self.particles.len()
            + self
                .children
                .iter()
                .map(|c| c.2.total_count())
                .sum::<usize>()
    }

    pub fn children(&self) -> impl Iterator<Item = &Sim> {
        self.children.iter().map(|c| &c.2)
    }

    fn spawn(&mut self, at: V3, emitter: Option<usize>) {
        if self.particles.len() >= self.max {
            return;
        }
        let rng = &mut self.rng;
        let (mut pos, mut vel) = (at, [0.0; 3]);
        if let Some(ei) = emitter {
            let e = &self.desc.emitters[ei];
            let d = e.directions;
            match &e.kind {
                EmitterKind::Sphere { dmin, dmax } => {
                    let dir = if d[2] == 0.0 {
                        let a = rng.f() * std::f32::consts::TAU;
                        [a.cos(), a.sin(), 0.0]
                    } else {
                        let z = rng.range(-1.0, 1.0);
                        let a = rng.f() * std::f32::consts::TAU;
                        let r = (1.0 - z * z).max(0.0).sqrt();
                        [r * a.cos(), r * a.sin(), z]
                    };
                    let dir = [dir[0] * d[0], dir[1] * d[1], dir[2] * d[2]];
                    let r = rng.range(*dmin, dmax.max(*dmin));
                    pos = add(pos, add(e.origin, mul(dir, r)));
                    let l = len(dir);
                    if l > 1e-6 {
                        vel = mul(dir, rng.range(e.speed.0, e.speed.1) / l);
                    }
                }
                EmitterKind::Box { dmin, dmax } => {
                    let mut p = [0.0; 3];
                    for k in 0..3 {
                        let lo = dmin[k].min(dmax[k]);
                        let hi = dmax[k];
                        let mag = rng.range(lo, hi);
                        let sign = if rng.f() < 0.5 { -1.0 } else { 1.0 };
                        p[k] = sign * mag * d[k];
                    }
                    pos = add(pos, add(e.origin, p));
                    let s = rng.range(e.speed.0, e.speed.1);
                    if s != 0.0 {
                        let a = rng.f() * std::f32::consts::TAU;
                        vel = [a.cos() * s, a.sin() * s, 0.0];
                    }
                }
            }
        }
        let mut p = Particle {
            pos,
            vel,
            age: 0.0,
            life: 1.0,
            size0: 20.0,
            size: 20.0,
            rot: [0.0; 3],
            angvel: [0.0; 3],
            color0: [1.0; 3],
            color: [1.0; 3],
            alpha0: 1.0,
            alpha: 1.0,
            seed: rng.next_u32(),
            osc_prev: [0.0; 3],
        };
        for i in &self.desc.inits {
            match i {
                Init::Lifetime { min, max, exp } => {
                    p.life = lerp(*min, *max, rng.f().powf(exp.max(0.01)))
                }
                Init::Size { min, max, exp } => {
                    p.size0 = lerp(*min, *max, rng.f().powf(exp.max(0.01)))
                }
                Init::Color { min, max } => {
                    for k in 0..3 {
                        p.color0[k] = rng.range(min[k], max[k]) / 255.0;
                    }
                }
                Init::Alpha { min, max } => p.alpha0 = rng.range(*min, *max),
                Init::Velocity { min, max, exp } => {
                    for k in 0..3 {
                        vel[k] += lerp(min[k], max[k], rng.f().powf(exp.max(0.01)));
                    }
                    p.vel = vel;
                }
                Init::Rotation { min, max } => {
                    for k in 0..3 {
                        p.rot[k] = rng.range(min[k], max[k]);
                    }
                }
                Init::AngularVelocity { min, max } => {
                    for k in 0..3 {
                        p.angvel[k] = rng.range(min[k], max[k]);
                    }
                }
                Init::TurbulentVelocity { smin, smax } => {
                    let a = rng.f() * std::f32::consts::TAU;
                    let s = rng.range(*smin, *smax);
                    p.vel = add(p.vel, [a.cos() * s, a.sin() * s, 0.0]);
                }
            }
        }
        p.vel = mul(p.vel, self.ov.speed);
        p.life = (p.life * self.ov.lifetime).max(0.01);
        p.size0 *= self.ov.size;
        p.alpha0 = (p.alpha0 * self.ov.alpha).clamp(0.0, 1.0);
        p.color0 = [
            p.color0[0] * self.ov.color[0],
            p.color0[1] * self.ov.color[1],
            p.color0[2] * self.ov.color[2],
        ];
        p.size = p.size0;
        p.color = p.color0;
        p.alpha = p.alpha0;
        self.spawned.push(p.pos);
        self.particles.push(p);
    }

    fn cp_pos(&self, cps: &[Option<V3>], id: usize) -> V3 {
        let base = self.desc.control_points.iter().find(|c| c.id == id);
        match (base, cps.get(id).copied().flatten()) {
            (Some(c), Some(m)) if c.follow_mouse => m,
            (Some(c), _) => c.offset,
            (None, _) => [0.0; 3],
        }
    }

    /// Advance by `dt` seconds. `cps[i]` = mouse position (object-local) for control points
    /// flagged to follow the mouse; None when the cursor is unknown.
    pub fn step(&mut self, dt: f32, cps: &[Option<V3>]) {
        self.step_with_sources(dt, cps, &[]);
    }

    fn step_with_sources(&mut self, dt: f32, cps: &[Option<V3>], follow: &[V3]) {
        let dt = dt.clamp(0.0, 0.25);
        self.time += dt;
        self.spawned.clear();
        self.died.clear();

        // Emission.
        for ei in 0..self.desc.emitters.len() {
            let e = &self.desc.emitters[ei];
            if e.duration > 0.0 && self.time > e.duration {
                continue;
            }
            self.accum[ei] += e.rate * self.ov.rate * dt;
            let n = self.accum[ei].floor();
            self.accum[ei] -= n;
            for _ in 0..(n as u32).min(10_000) {
                let at = if follow.is_empty() {
                    [0.0; 3]
                } else {
                    follow[(self.rng.next_u32() as usize) % follow.len()]
                };
                self.spawn(at, Some(ei));
            }
        }

        // Update + retire.
        let t = self.time;
        let attract: Vec<(V3, f32, f32)> = self
            .desc
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Attract {
                    cp,
                    origin,
                    scale,
                    threshold,
                } => Some((add(self.cp_pos(cps, *cp), *origin), *scale, *threshold)),
                _ => None,
            })
            .collect();
        let vortex: Vec<(V3, f32, f32, f32, f32)> = self
            .desc
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Vortex {
                    cp,
                    offset,
                    dinner,
                    douter,
                    sinner,
                    souter,
                    ..
                } => Some((
                    add(self.cp_pos(cps, *cp), *offset),
                    *dinner,
                    *douter,
                    *sinner,
                    *souter,
                )),
                _ => None,
            })
            .collect();
        let mut i = 0;
        while i < self.particles.len() {
            let p = &mut self.particles[i];
            p.age += dt;
            if p.age >= p.life {
                self.died.push(p.pos);
                self.particles.swap_remove(i);
                continue;
            }
            let lf = p.age / p.life;
            let mut alpha = p.alpha0;
            let mut size = p.size0;
            let mut color = p.color0;
            let mut ai = 0u32;
            let mut moved = false;
            for (k, op) in self.desc.ops.iter().enumerate() {
                let k = k as u32;
                match op {
                    Op::Movement { gravity, drag } => {
                        p.vel = add(p.vel, mul(*gravity, dt));
                        p.vel = mul(p.vel, (1.0 - drag * dt).max(0.0));
                        p.pos = add(p.pos, mul(p.vel, dt));
                        moved = true;
                    }
                    Op::AngularMovement { force, drag } => {
                        p.angvel = add(p.angvel, mul(*force, dt));
                        p.angvel = mul(p.angvel, (1.0 - drag * dt).max(0.0));
                        p.rot = add(p.rot, mul(p.angvel, dt));
                    }
                    Op::AlphaFade { fade_in, fade_out } => {
                        let fi = if *fade_in > 0.0 {
                            (lf / fade_in).min(1.0)
                        } else {
                            1.0
                        };
                        let fo = if *fade_out > 0.0 {
                            ((1.0 - lf) / fade_out).min(1.0)
                        } else {
                            1.0
                        };
                        alpha *= fi.max(0.0) * fo.max(0.0);
                    }
                    Op::AlphaChange { t0, t1, v0, v1 } => {
                        alpha *= lerp(*v0, *v1, ramp(lf, *t0, *t1))
                    }
                    Op::SizeChange { t0, t1, v0, v1 } => size *= lerp(*v0, *v1, ramp(lf, *t0, *t1)),
                    Op::ColorChange { t0, t1, v0, v1 } => {
                        let c = lerp3(*v0, *v1, ramp(lf, *t0, *t1));
                        color = [color[0] * c[0], color[1] * c[1], color[2] * c[2]];
                    }
                    Op::OscAlpha(o) | Op::OscSize(o) => {
                        let fr = lerp(o.fmin, o.fmax, hash01(p.seed, k * 3));
                        let ph = lerp(o.pmin, o.pmax, hash01(p.seed, k * 3 + 1));
                        let w = 0.5 + 0.5 * (std::f32::consts::TAU * fr * p.age + ph).sin();
                        let m = lerp(o.smin, o.smax, w);
                        if matches!(op, Op::OscAlpha(_)) {
                            alpha *= m;
                        } else {
                            size *= m;
                        }
                    }
                    Op::OscPosition { osc: o, mask } => {
                        let fr = lerp(o.fmin, o.fmax, hash01(p.seed, k * 3));
                        let ph = lerp(o.pmin, o.pmax, hash01(p.seed, k * 3 + 1));
                        let sc = lerp(o.smin, o.smax, hash01(p.seed, k * 3 + 2));
                        let s = (std::f32::consts::TAU * fr * p.age + ph).sin() * sc;
                        // Different phase per axis so motion is not purely diagonal.
                        let c = (std::f32::consts::TAU * fr * p.age + ph * 1.7).cos() * sc;
                        let d = [s * mask[0], c * mask[1], s * mask[2]];
                        p.pos = add(
                            p.pos,
                            [
                                d[0] - p.osc_prev[0],
                                d[1] - p.osc_prev[1],
                                d[2] - p.osc_prev[2],
                            ],
                        );
                        p.osc_prev = d;
                    }
                    Op::Turbulence {
                        smin,
                        smax,
                        scale,
                        timescale,
                        mask,
                    } => {
                        let sp = lerp(*smin, *smax, hash01(p.seed, k * 3));
                        let (nx, ny) = curl_noise(
                            p.pos[0] * scale,
                            p.pos[1] * scale,
                            t * timescale + ai as f32,
                        );
                        p.vel = add(p.vel, [nx * sp * mask[0] * dt, ny * sp * mask[1] * dt, 0.0]);
                        ai += 1;
                    }
                    Op::Vortex { .. } | Op::Attract { .. } => {}
                }
            }
            for (c, scale, thr) in &attract {
                let d = [c[0] - p.pos[0], c[1] - p.pos[1], c[2] - p.pos[2]];
                let l = len(d);
                if l < *thr && l > 1e-3 {
                    p.vel = add(p.vel, mul(d, scale * dt / l));
                }
            }
            for (c, di, dout, si, so) in &vortex {
                let d = [p.pos[0] - c[0], p.pos[1] - c[1]];
                let l = (d[0] * d[0] + d[1] * d[1]).sqrt();
                if l > 1e-3 && l < *dout {
                    let s = if l <= *di {
                        *si
                    } else {
                        lerp(*si, *so, ramp(l, *di, *dout))
                    };
                    p.vel = add(p.vel, [-d[1] / l * s * dt, d[0] / l * s * dt, 0.0]);
                }
            }
            if !moved {
                // No movement operator: particles still travel at their initial velocity.
                p.pos = add(p.pos, mul(p.vel, dt));
            }
            p.alpha = alpha.clamp(0.0, 1.0);
            p.size = size.max(0.0);
            p.color = color;
            i += 1;
        }

        // Children.
        let positions: Vec<V3> = self.particles.iter().map(|p| p.pos).collect();
        let (spawned, died) = (
            std::mem::take(&mut self.spawned),
            std::mem::take(&mut self.died),
        );
        for (kind, origin, child) in &mut self.children {
            match kind {
                ChildKind::Static => child.step_with_sources(dt, cps, &[*origin]),
                ChildKind::EventFollow => {
                    if positions.is_empty() {
                        child.step_with_sources(dt, cps, &[]);
                        // No parents → nothing to follow; drop the emission we just did.
                        child.particles.retain(|p| p.age > 0.0);
                    } else {
                        let src: Vec<V3> = positions.iter().map(|p| add(*p, *origin)).collect();
                        child.step_with_sources(dt, cps, &src);
                    }
                }
                ChildKind::EventSpawn | ChildKind::EventDeath => {
                    let src = if *kind == ChildKind::EventSpawn {
                        &spawned
                    } else {
                        &died
                    };
                    child.step_with_sources(dt, cps, &[]);
                    child.particles.retain(|p| p.age > 0.0 || false);
                    // Burst: a few particles at every event position.
                    let burst = (child.desc.emitters.first().map(|e| e.rate).unwrap_or(10.0) / 10.0)
                        .clamp(1.0, 10.0) as usize;
                    for at in src {
                        for _ in 0..burst {
                            let ei = if child.desc.emitters.is_empty() {
                                None
                            } else {
                                Some(0)
                            };
                            child.spawn(add(*at, *origin), ei);
                        }
                    }
                }
            }
        }
        self.spawned = spawned;
        self.died = died;
    }

    /// Simulate `secs` ahead in coarse steps (prewarm for `starttime`).
    pub fn prewarm(&mut self, secs: f32) {
        let secs = secs.min(20.0);
        let mut t = 0.0;
        while t < secs {
            self.step(1.0 / 15.0, &[]);
            t += 1.0 / 15.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snow() -> Value {
        json!({
            "maxcount": 300, "starttime": 0, "material": "materials/presets/snowparticles.json",
            "emitter": [{"name": "sphererandom", "directions": "1 0 0", "distancemin": 10, "distancemax": 2160, "origin": "0 1300 0", "rate": 15}],
            "initializer": [
                {"name": "lifetimerandom", "min": 10, "max": 20},
                {"name": "sizerandom", "min": 50, "max": 100},
                {"name": "velocityrandom", "min": "0 -100 0", "max": "0 -200 0"},
                {"name": "colorrandom", "min": "0 128 255", "max": "170 255 255"}
            ],
            "operator": [
                {"name": "movement", "drag": -0.1, "gravity": "0 5 0"},
                {"name": "oscillateposition", "frequencymin": 0.8, "frequencymax": 1, "mask": "1 0.5 0", "scalemin": 20, "scalemax": 100},
                {"name": "alphafade", "fadeintime": 0.1},
                {"name": "controlpointattract", "controlpoint": 1, "scale": -1000, "threshold": 200}
            ],
            "renderer": [{"name": "sprite"}],
            "controlpoint": [{"id": 0, "flags": 0}, {"id": 1, "flags": 1}]
        })
    }

    fn none(_: &str) -> Option<Value> {
        None
    }

    #[test]
    fn parse_real_shape() {
        let d = parse_system(&snow(), &none, 0).unwrap();
        assert_eq!(d.maxcount, 300);
        assert_eq!(d.emitters.len(), 1);
        assert_eq!(
            d.emitters[0].kind,
            EmitterKind::Sphere {
                dmin: 10.0,
                dmax: 2160.0
            }
        );
        assert_eq!(d.emitters[0].origin, [0.0, 1300.0, 0.0]);
        assert_eq!(d.inits.len(), 4);
        assert_eq!(d.ops.len(), 4);
        assert!(d.control_points[1].follow_mouse && !d.control_points[0].follow_mouse);
        assert!(d.unsupported.is_empty());
    }

    #[test]
    fn unknown_blocks_reported_not_fatal() {
        let mut v = snow();
        v["operator"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "remapvalue"}));
        let d = parse_system(&v, &none, 0).unwrap();
        assert_eq!(d.unsupported, vec!["operator remapvalue".to_string()]);
        assert!(parse_system(&json!({"emitter": [{"name": "nope"}]}), &none, 0).is_err());
    }

    #[test]
    fn emission_rate_lifetime_and_cap() {
        let d = parse_system(&snow(), &none, 0).unwrap();
        let mut s = Sim::new(d.clone(), Overrides::default(), 7);
        for _ in 0..30 {
            s.step(1.0 / 30.0, &[]);
        }
        // 15/s for 1 s (± float accumulation)
        assert!(
            (14..=15).contains(&s.particles.len()),
            "{}",
            s.particles.len()
        );
        // count override caps the population, rate override scales emission
        let ov = Overrides {
            count: 0.1,
            rate: 100.0,
            ..Default::default()
        };
        let mut s = Sim::new(d, ov, 7);
        for _ in 0..60 {
            s.step(1.0 / 30.0, &[]);
        }
        assert_eq!(s.particles.len(), 30);
    }

    #[test]
    fn particles_fall_fade_and_die() {
        let v = json!({
            "maxcount": 10,
            "emitter": [{"name": "sphererandom", "distancemax": 0, "rate": 1000}],
            "initializer": [{"name": "lifetimerandom", "min": 1, "max": 1}, {"name": "velocityrandom", "min": "0 -100 0", "max": "0 -100 0"}],
            "operator": [{"name": "movement"}, {"name": "alphafade", "fadeintime": 0.5, "fadeouttime": 0.5}]
        });
        let mut s = Sim::new(parse_system(&v, &none, 0).unwrap(), Overrides::default(), 1);
        s.step(0.01, &[]);
        assert_eq!(s.particles.len(), 10);
        for _ in 0..49 {
            s.step(0.01, &[]);
        }
        let p = &s.particles[0];
        assert!((p.pos[1] + 49.0).abs() < 2.0, "{:?}", p.pos);
        assert!(p.alpha > 0.9, "alpha at mid-life {}", p.alpha);
        for _ in 0..60 {
            s.step(0.01, &[]);
        }
        // first batch died, refilled by the emitter at the cap
        assert!(s.particles.iter().all(|p| p.age < 0.7));
    }

    #[test]
    fn size_and_color_change() {
        let v = json!({
            "maxcount": 1,
            "emitter": [{"name": "boxrandom", "distancemax": "0 0 0", "rate": 100}],
            "initializer": [{"name": "lifetimerandom", "min": 2, "max": 2}, {"name": "sizerandom", "min": 10, "max": 10}],
            "operator": [{"name": "sizechange", "startvalue": 1, "endvalue": 3}, {"name": "colorchange", "startvalue": "1 1 1", "endvalue": "1 0 0"}]
        });
        let mut s = Sim::new(parse_system(&v, &none, 0).unwrap(), Overrides::default(), 3);
        s.step(0.001, &[]);
        for _ in 0..100 {
            s.step(0.01, &[]);
        }
        let p = &s.particles[0];
        assert!((p.size - 20.0).abs() < 0.5, "{}", p.size);
        assert!(
            (p.color[1] - 0.5).abs() < 0.02 && (p.color[0] - 1.0).abs() < 1e-3,
            "{:?}",
            p.color
        );
    }

    #[test]
    fn mouse_repels() {
        let v = json!({
            "maxcount": 1,
            "emitter": [{"name": "sphererandom", "distancemax": 0, "rate": 100}],
            "initializer": [{"name": "lifetimerandom", "min": 10, "max": 10}, {"name": "velocityrandom", "min": "0 0 0", "max": "0 0 0"}],
            "operator": [{"name": "movement"}, {"name": "controlpointattract", "controlpoint": 1, "scale": -1000, "threshold": 200}],
            "controlpoint": [{"id": 1, "flags": 1}]
        });
        let mut s = Sim::new(parse_system(&v, &none, 0).unwrap(), Overrides::default(), 3);
        let cps = [None, Some([50.0, 0.0, 0.0])];
        for _ in 0..30 {
            s.step(1.0 / 30.0, &cps);
        }
        assert!(
            s.particles[0].pos[0] < -5.0,
            "pushed away from the cursor: {:?}",
            s.particles[0].pos
        );
    }

    #[test]
    fn children_follow_parents() {
        let child = json!({
            "maxcount": 50,
            "emitter": [{"name": "sphererandom", "distancemax": 0, "rate": 30}],
            "initializer": [{"name": "lifetimerandom", "min": 0.5, "max": 0.5}]
        });
        let parent = json!({
            "maxcount": 1,
            "emitter": [{"name": "sphererandom", "distancemax": 0, "origin": "500 0 0", "rate": 100}],
            "initializer": [{"name": "lifetimerandom", "min": 10, "max": 10}, {"name": "velocityrandom", "min": "0 0 0", "max": "0 0 0"}],
            "children": [{"name": "particles/trail.json", "type": "eventfollow"}]
        });
        let load = |n: &str| (n == "particles/trail.json").then(|| child.clone());
        let d = parse_system(&parent, &load, 0).unwrap();
        assert_eq!(d.children.len(), 1);
        let mut s = Sim::new(d, Overrides::default(), 9);
        for _ in 0..30 {
            s.step(1.0 / 30.0, &[]);
        }
        let c = s.children().next().unwrap();
        assert!(!c.particles.is_empty());
        assert!(
            c.particles.iter().all(|p| (p.pos[0] - 500.0).abs() < 1.0),
            "children spawn at the parent"
        );
        assert!(s.total_count() > 1);
    }

    #[test]
    fn overrides_parse() {
        let m: Map<String, Value> = serde_json::from_str(
            r#"{"rate": 2, "size": 0.5, "colorn": "1 0.5 0", "brightness": 2}"#,
        )
        .unwrap();
        let o = Overrides::parse(&m);
        assert_eq!((o.rate, o.size, o.count), (2.0, 0.5, 1.0));
        assert_eq!(o.color, [2.0, 1.0, 0.0]);
    }

    #[test]
    fn curl_noise_is_divergence_free() {
        let h = 1e-3;
        for &(x, y, t) in &[(0.3f32, 0.7f32, 0.0f32), (2.0, -1.0, 3.0)] {
            let (ax, _) = curl_noise(x + h, y, t);
            let (bx, _) = curl_noise(x - h, y, t);
            let (_, ay) = curl_noise(x, y + h, t);
            let (_, by) = curl_noise(x, y - h, t);
            let div = (ax - bx) / (2.0 * h) + (ay - by) / (2.0 * h);
            assert!(div.abs() < 1e-2, "{div}");
        }
    }

    #[test]
    #[ignore = "parses every particle system in the real workshop folders"]
    fn real_library_parses() {
        let d = super::super::steam::discover(&Default::default());
        let idx = super::super::project::Index::build(&d);
        let (mut ok, mut err) = (0, 0);
        for p in idx
            .presets
            .iter()
            .filter(|p| p.kind == super::super::project::PresetType::Scene)
        {
            let pkg = std::fs::read_dir(&p.dir).ok().and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .find(|x| x.extension().is_some_and(|e| e == "pkg"))
            });
            let pkg = pkg.and_then(|x| super::super::pkg::Pkg::open(&x).ok());
            let vfs = super::super::vfs::Vfs::new(Some(&p.dir), pkg, d.assets_dir().as_deref());
            let names: Vec<String> = vfs
                .pkg
                .as_ref()
                .map(|k| {
                    k.entries
                        .keys()
                        .filter(|n| n.starts_with("particles/") && n.ends_with(".json"))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            for n in names {
                let load = |x: &str| vfs.read_json(x).ok();
                match vfs
                    .read_json(&n)
                    .map_err(|e| e)
                    .and_then(|v| parse_system(&v, &load, 0))
                {
                    Ok(_) => ok += 1,
                    Err(_) => err += 1,
                }
            }
        }
        eprintln!("particle systems parsed: ok={ok} err={err}");
        assert!(ok > 100);
    }
}
