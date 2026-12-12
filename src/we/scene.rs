//! `scene.json` → a flat, renderer-friendly scene description (pure; unit-tested).

use super::vfs::Vfs;
use serde_json::{Map, Value};

/// Unwrap user-property bindings: `{"user": "x", "value": 1}` → `1`.
pub fn val(v: &Value) -> &Value {
    match v {
        Value::Object(o) if o.contains_key("value") => &o["value"],
        _ => v,
    }
}

fn prop_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "1".into()
            } else {
                "0".into()
            }
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 => format!("{}", f as i64),
            Some(f) => format!("{f}"),
            None => n.to_string(),
        },
        o => o.to_string(),
    }
}

/// Replace user-property bindings in a scene tree with the project's current property values:
///  * `{"user": "name", "value": v}` → `properties.name.value` (or `v` if the property is unknown)
///  * `{"user": {"name": "style", "condition": "1"}, "value": v}` → `properties.style.value == "1"`
/// `props` is `project.json` → `general.properties`.
pub fn resolve_user_properties(v: &mut Value, props: &Map<String, Value>) {
    match v {
        Value::Object(o) if o.contains_key("user") && o.len() <= 3 => {
            let fallback = o.get("value").cloned().unwrap_or(Value::Null);
            let resolved = match &o["user"] {
                Value::String(name) => props
                    .get(name)
                    .and_then(|p| p.get("value"))
                    .cloned()
                    .unwrap_or(fallback),
                Value::Object(u) => {
                    let name = u.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    match (
                        props.get(name).and_then(|p| p.get("value")),
                        u.get("condition"),
                    ) {
                        (Some(pv), Some(cond)) => Value::Bool(prop_string(pv) == prop_string(cond)),
                        _ => fallback,
                    }
                }
                _ => fallback,
            };
            *v = resolved;
        }
        Value::Object(o) => o
            .values_mut()
            .for_each(|x| resolve_user_properties(x, props)),
        Value::Array(a) => a.iter_mut().for_each(|x| resolve_user_properties(x, props)),
        _ => {}
    }
}

/// Which layer property a timeline animation drives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimProp {
    Origin,
    Scale,
    Angles,
    Alpha,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    pub frame: f32,
    pub value: f32,
    /// Bezier handles (value offsets): outgoing (`front`) and incoming (`back`).
    pub front: f32,
    pub back: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimMode {
    Loop,
    Mirror,
    Single,
}

/// A WE timeline animation (`{"animation": {"c0": [keys], "options": {...}, "relative": ..}, "value": ..}`).
#[derive(Clone, Debug, PartialEq)]
pub struct PropAnim {
    pub prop: AnimProp,
    pub channels: Vec<Vec<Key>>,
    pub fps: f32,
    pub length: f32,
    pub mode: AnimMode,
    /// Relative animations are added to the static value; absolute ones replace it.
    pub relative: bool,
    pub base: [f32; 3],
}

impl PropAnim {
    fn frame_at(&self, t: f32) -> f32 {
        let f = t.max(0.0) * self.fps;
        let len = self.length.max(1e-3);
        match self.mode {
            AnimMode::Loop => f % len,
            AnimMode::Single => f.min(len),
            AnimMode::Mirror => {
                let m = f % (2.0 * len);
                if m > len {
                    2.0 * len - m
                } else {
                    m
                }
            }
        }
    }

    fn channel(keys: &[Key], f: f32) -> f32 {
        let Some(first) = keys.first() else {
            return 0.0;
        };
        if f <= first.frame {
            return first.value;
        }
        for w in keys.windows(2) {
            let (a, b) = (w[0], w[1]);
            if f <= b.frame {
                let span = (b.frame - a.frame).max(1e-6);
                let t = ((f - a.frame) / span).clamp(0.0, 1.0);
                // Cubic Bezier in value space with WE's handle offsets as control points.
                let (p0, p1, p2, p3) = (a.value, a.value + a.front, b.value + b.back, b.value);
                let u = 1.0 - t;
                return u * u * u * p0
                    + 3.0 * u * u * t * p1
                    + 3.0 * u * t * t * p2
                    + t * t * t * p3;
            }
        }
        keys.last().unwrap().value
    }

    /// Animated value (3 components; alpha uses `[0]`).
    pub fn eval(&self, t: f32) -> [f32; 3] {
        let f = self.frame_at(t);
        let mut out = self.base;
        for (i, keys) in self.channels.iter().enumerate().take(3) {
            if keys.is_empty() {
                continue;
            }
            let v = Self::channel(keys, f);
            out[i] = if self.relative { self.base[i] + v } else { v };
        }
        out
    }
}

fn parse_anims(ob: &Value) -> Vec<PropAnim> {
    let mut out = Vec::new();
    for (k, prop) in [
        ("origin", AnimProp::Origin),
        ("scale", AnimProp::Scale),
        ("angles", AnimProp::Angles),
        ("alpha", AnimProp::Alpha),
    ] {
        let Some(v) = ob.get(k) else { continue };
        let Some(a) = v.get("animation") else {
            continue;
        };
        let opts = a.get("options");
        let fnum = |o: Option<&Value>, k: &str, d: f32| {
            o.and_then(|o| o.get(k)).and_then(f32_of).unwrap_or(d)
        };
        let mut channels = Vec::new();
        for c in ["c0", "c1", "c2"] {
            let keys: Vec<Key> = a
                .get(c)
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|key| Key {
                            frame: fnum(Some(key), "frame", 0.0),
                            value: fnum(Some(key), "value", 0.0),
                            front: key
                                .get("front")
                                .and_then(|h| h.get("y"))
                                .and_then(f32_of)
                                .unwrap_or(0.0),
                            back: key
                                .get("back")
                                .and_then(|h| h.get("y"))
                                .and_then(f32_of)
                                .unwrap_or(0.0),
                        })
                        .collect()
                })
                .unwrap_or_default();
            channels.push(keys);
        }
        if channels.iter().all(|c| c.is_empty()) {
            continue;
        }
        let base = match prop {
            AnimProp::Alpha => [v.get("value").and_then(f32_of).unwrap_or(1.0), 0.0, 0.0],
            AnimProp::Scale => vecn(v.get("value"), [1.0; 3]),
            _ => vecn(v.get("value"), [0.0; 3]),
        };
        let mode = match opts.and_then(|o| o.get("mode")).and_then(|m| m.as_str()) {
            Some("mirror") => AnimMode::Mirror,
            Some("single") => AnimMode::Single,
            _ => AnimMode::Loop,
        };
        out.push(PropAnim {
            prop,
            channels,
            fps: fnum(opts, "fps", 30.0).max(0.001),
            length: fnum(opts, "length", 60.0).max(1.0),
            mode,
            relative: a.get("relative").and_then(|r| r.as_bool()).unwrap_or(false),
            base,
        });
    }
    out
}

pub fn get<'a>(o: &'a Value, k: &str) -> Option<&'a Value> {
    o.get(k).map(val).filter(|v| !v.is_null())
}

pub fn f32_of(v: &Value) -> Option<f32> {
    match val(v) {
        Value::Number(n) => n.as_f64().map(|x| x as f32),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
    .filter(|x| x.is_finite())
}

/// Parse "x y z" strings (or numbers / arrays) into N floats, filling missing with `def`.
pub fn vecn<const N: usize>(v: Option<&Value>, def: [f32; N]) -> [f32; N] {
    let mut out = def;
    match v.map(val) {
        Some(Value::String(s)) => {
            for (i, p) in s.split_whitespace().take(N).enumerate() {
                if let Some(x) = p.parse::<f32>().ok().filter(|x| x.is_finite()) {
                    out[i] = x;
                }
            }
        }
        Some(Value::Array(a)) => {
            for (i, x) in a.iter().take(N).enumerate() {
                if let Some(f) = f32_of(x) {
                    out[i] = f;
                }
            }
        }
        Some(n @ Value::Number(_)) => {
            if let Some(f) = f32_of(n) {
                out = [f; N];
            }
        }
        _ => {}
    }
    out
}

pub fn bool_of(v: Option<&Value>, def: bool) -> bool {
    match v.map(val) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => match s.trim() {
            "true" | "1" => true,
            "false" | "0" => false,
            _ => def,
        },
        _ => def,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendMode {
    Opaque,
    Translucent,
    Additive,
}

impl BlendMode {
    pub fn parse(s: Option<&str>) -> BlendMode {
        match s.unwrap_or("translucent").to_ascii_lowercase().as_str() {
            "normal" | "disabled" | "opaque" => BlendMode::Opaque,
            "additive" => BlendMode::Additive,
            _ => BlendMode::Translucent,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LayerKind {
    /// Own texture via model → material.
    Image,
    /// Solid colour (models/util/solidlayer.json).
    Solid,
    /// Effect-only layers that operate on what is behind them (fullscreen/compose/project).
    Compose,
    /// Particle system (`particle` object); simulated + drawn by `particles.rs`.
    Particle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PassOverride {
    pub constants: Map<String, Value>,
    pub textures: Vec<Option<String>>,
    pub combos: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectRef {
    pub file: String,
    pub name: String,
    pub visible: bool,
    pub passes: Vec<PassOverride>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: i64,
    pub name: String,
    pub kind: LayerKind,
    pub parent: Option<i64>,
    pub origin: [f32; 3],
    pub scale: [f32; 3],
    pub angles: [f32; 3],
    pub size: [f32; 2],
    pub visible: bool,
    pub alpha: f32,
    pub color: [f32; 3],
    pub brightness: f32,
    pub texture: Option<String>,
    pub shader: String,
    pub blend: BlendMode,
    pub color_blend_mode: i32,
    pub parallax_depth: [f32; 2],
    pub effects: Vec<EffectRef>,
    pub puppet: bool,
    /// Material constant values (e.g. "Alpha", "Brightness") for genericimage shaders.
    pub material_constants: Map<String, Value>,
    /// Particle system definition file (LayerKind::Particle).
    pub particle: Option<String>,
    /// Per-instance particle overrides (`instanceoverride`: rate/count/size/speed/alpha/...).
    pub instance_override: Map<String, Value>,
    /// Timeline keyframe animations on origin/scale/angles/alpha.
    pub anims: Vec<PropAnim>,
    /// Material file of image/solid layers (used to run non-stock layer shaders).
    pub material: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneDesc {
    pub width: f32,
    pub height: f32,
    pub clear: [f32; 3],
    pub layers: Vec<Layer>,
    /// Objects we did not import, with the reason (logged + shown in `status`).
    pub skipped: Vec<String>,
    pub camera_shake: bool,
    /// Vertical field of view (degrees) of the perspective camera used for 3D particles.
    pub fov: f32,
    pub camera_parallax: bool,
    pub parallax_amount: f32,
    pub parallax_delay: f32,
    pub parallax_mouse: f32,
    pub bloom: bool,
    /// The preset's user properties (`project.json` general.properties), for `usershadervalues`.
    pub user_props: Map<String, Value>,
}

fn texture_from_material(mat: &Value) -> (Option<String>, String, BlendMode, Map<String, Value>) {
    let pass = mat
        .get("passes")
        .and_then(|p| p.as_array())
        .and_then(|a| a.first());
    let Some(pass) = pass else {
        return (None, String::new(), BlendMode::Translucent, Map::new());
    };
    let tex = pass
        .get("textures")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|t| t.as_str())
        .map(String::from);
    let shader = pass
        .get("shader")
        .and_then(|s| s.as_str())
        .unwrap_or("genericimage2")
        .to_string();
    let blend = BlendMode::parse(pass.get("blending").and_then(|b| b.as_str()));
    let consts = pass
        .get("constantshadervalues")
        .and_then(|c| c.as_object())
        .cloned()
        .unwrap_or_default();
    (tex, shader, blend, consts)
}

pub fn parse_effects(ob: &Value) -> Vec<EffectRef> {
    let Some(arr) = ob.get("effects").and_then(|e| e.as_array()) else {
        return vec![];
    };
    arr.iter()
        .filter_map(|e| {
            let file = e.get("file")?.as_str()?.to_string();
            let passes = e
                .get("passes")
                .and_then(|p| p.as_array())
                .map(|ps| {
                    ps.iter()
                        .map(|p| PassOverride {
                            constants: p
                                .get("constantshadervalues")
                                .and_then(|c| c.as_object())
                                .cloned()
                                .unwrap_or_default(),
                            textures: p
                                .get("textures")
                                .and_then(|t| t.as_array())
                                .map(|a| a.iter().map(|x| x.as_str().map(String::from)).collect())
                                .unwrap_or_default(),
                            combos: p
                                .get("combos")
                                .and_then(|c| c.as_object())
                                .cloned()
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(EffectRef {
                name: e
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string(),
                visible: bool_of(e.get("visible"), true),
                file,
                passes,
            })
        })
        .collect()
}

pub fn parse_scene(scene: &Value, vfs: &Vfs) -> SceneDesc {
    let general = scene.get("general").cloned().unwrap_or(Value::Null);
    let ortho = general.get("orthogonalprojection");
    let width = ortho
        .and_then(|o| o.get("width"))
        .and_then(f32_of)
        .unwrap_or(1920.0)
        .max(1.0);
    let height = ortho
        .and_then(|o| o.get("height"))
        .and_then(f32_of)
        .unwrap_or(1080.0)
        .max(1.0);
    let clear = vecn(general.get("clearcolor"), [0.0, 0.0, 0.0]);
    let mut layers = Vec::new();
    let mut skipped = Vec::new();
    for ob in scene
        .get("objects")
        .and_then(|o| o.as_array())
        .cloned()
        .unwrap_or_default()
    {
        let name = ob
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string();
        let id = ob.get("id").and_then(|i| i.as_i64()).unwrap_or(-1);
        if let Some(pf) = get(&ob, "particle").and_then(|v| v.as_str()) {
            layers.push(Layer {
                id,
                name: name.clone(),
                kind: LayerKind::Particle,
                parent: ob.get("parent").and_then(|p| p.as_i64()),
                origin: vecn(get(&ob, "origin"), [0.0; 3]),
                scale: vecn(get(&ob, "scale"), [1.0; 3]),
                angles: vecn(get(&ob, "angles"), [0.0; 3]),
                size: [0.0, 0.0],
                visible: bool_of(get(&ob, "visible"), true),
                alpha: get(&ob, "alpha").and_then(f32_of).unwrap_or(1.0),
                color: vecn(get(&ob, "color"), [1.0; 3]),
                brightness: get(&ob, "brightness").and_then(f32_of).unwrap_or(1.0),
                texture: None,
                shader: String::new(),
                blend: BlendMode::Additive,
                color_blend_mode: 0,
                parallax_depth: vecn(get(&ob, "parallaxDepth"), [0.0, 0.0]),
                effects: vec![],
                puppet: false,
                material_constants: Map::new(),
                particle: Some(pf.to_string()),
                instance_override: ob
                    .get("instanceoverride")
                    .and_then(|o| o.as_object())
                    .cloned()
                    .unwrap_or_default(),
                anims: parse_anims(&ob),
                material: None,
            });
            continue;
        }
        let what = if get(&ob, "text").is_some() {
            Some("text layer")
        } else if get(&ob, "sound").is_some() {
            Some("sound (audio playback not supported)")
        } else if get(&ob, "light").is_some() {
            Some("light")
        } else if get(&ob, "model").is_some() {
            Some("3D model")
        } else {
            None
        };
        let image = get(&ob, "image").and_then(|v| v.as_str()).map(String::from);
        if what.is_some() || image.is_none() {
            // Plain transform groups (no image) are still needed as parents.
            let is_group = what.is_none();
            if is_group {
                layers.push(Layer {
                    id,
                    name: name.clone(),
                    kind: LayerKind::Compose,
                    parent: ob.get("parent").and_then(|p| p.as_i64()),
                    origin: vecn(get(&ob, "origin"), [0.0; 3]),
                    scale: vecn(get(&ob, "scale"), [1.0; 3]),
                    angles: vecn(get(&ob, "angles"), [0.0; 3]),
                    size: [0.0, 0.0],
                    visible: false, // groups are never drawn themselves
                    alpha: 1.0,
                    color: [1.0; 3],
                    brightness: 1.0,
                    texture: None,
                    shader: String::new(),
                    blend: BlendMode::Translucent,
                    color_blend_mode: 0,
                    parallax_depth: [0.0, 0.0],
                    effects: vec![],
                    puppet: false,
                    material_constants: Map::new(),
                    particle: None,
                    instance_override: Map::new(),
                    anims: parse_anims(&ob),
                    material: None,
                });
            } else {
                skipped.push(format!("#{id} '{name}': {}", what.unwrap()));
            }
            continue;
        }
        let image = image.unwrap();
        let model = match vfs.read_json(&image) {
            Ok(m) => m,
            Err(e) => {
                skipped.push(format!("#{id} '{name}': {e}"));
                continue;
            }
        };
        let kind = if image.contains("util/solidlayer") || bool_of(model.get("solidlayer"), false) {
            LayerKind::Solid
        } else if image.contains("util/fullscreenlayer")
            || image.contains("util/composelayer")
            || image.contains("util/projectlayer")
            || bool_of(model.get("fullscreen"), false)
        {
            LayerKind::Compose
        } else {
            LayerKind::Image
        };
        let (texture, shader, blend, material_constants) =
            match model.get("material").and_then(|m| m.as_str()) {
                Some(mp) => match vfs.read_json(mp) {
                    Ok(mat) => texture_from_material(&mat),
                    Err(e) => {
                        skipped.push(format!("#{id} '{name}': material {e}"));
                        continue;
                    }
                },
                None => (None, String::new(), BlendMode::Translucent, Map::new()),
            };
        let mut size = vecn(get(&ob, "size"), [0.0, 0.0]);
        if size[0] <= 0.0 || size[1] <= 0.0 {
            let w = model.get("width").and_then(f32_of).unwrap_or(0.0);
            let h = model.get("height").and_then(f32_of).unwrap_or(0.0);
            size = [w, h];
        }
        layers.push(Layer {
            id,
            name,
            kind,
            parent: ob.get("parent").and_then(|p| p.as_i64()),
            origin: vecn(get(&ob, "origin"), [0.0; 3]),
            scale: vecn(get(&ob, "scale"), [1.0; 3]),
            angles: vecn(get(&ob, "angles"), [0.0; 3]),
            size,
            visible: bool_of(get(&ob, "visible"), true),
            alpha: get(&ob, "alpha").and_then(f32_of).unwrap_or(1.0),
            color: vecn(get(&ob, "color"), [1.0; 3]),
            brightness: get(&ob, "brightness").and_then(f32_of).unwrap_or(1.0),
            texture,
            shader,
            blend,
            color_blend_mode: get(&ob, "colorBlendMode").and_then(f32_of).unwrap_or(0.0) as i32,
            parallax_depth: vecn(get(&ob, "parallaxDepth"), [0.0, 0.0]),
            effects: parse_effects(&ob),
            puppet: model.get("puppet").is_some(),
            material_constants,
            particle: None,
            instance_override: Map::new(),
            anims: parse_anims(&ob),
            material: model
                .get("material")
                .and_then(|m| m.as_str())
                .map(String::from),
        });
    }
    // Visibility is authored separately from drawability: locators never draw, but
    // a visible locator must not suppress its children. Resolve once, including
    // forward references and parents whose own renderer is unsupported.
    let parents: std::collections::HashMap<_, _> = scene
        .get("objects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|ob| {
            Some((
                ob.get("id")?.as_i64()?,
                (
                    bool_of(get(ob, "visible"), true),
                    ob.get("parent").and_then(Value::as_i64),
                ),
            ))
        })
        .collect();
    for layer in &mut layers {
        let mut parent = layer.parent;
        // A longer chain must contain a cycle.
        for _ in 0..parents.len() {
            let Some(&(visible, next)) = parent.and_then(|id| parents.get(&id)) else {
                break;
            };
            if !visible {
                layer.visible = false;
                break;
            }
            parent = next;
        }
    }
    SceneDesc {
        width,
        height,
        clear,
        layers,
        skipped,
        camera_shake: bool_of(general.get("camerashake"), false),
        fov: general
            .get("fov")
            .and_then(|v| v.as_f64())
            .map(|f| f as f32)
            .filter(|f| *f > 1.0 && *f < 170.0)
            .unwrap_or(50.0),
        camera_parallax: bool_of(general.get("cameraparallax"), false),
        parallax_amount: general
            .get("cameraparallaxamount")
            .and_then(f32_of)
            .unwrap_or(0.5),
        parallax_delay: general
            .get("cameraparallaxdelay")
            .and_then(f32_of)
            .unwrap_or(0.1),
        parallax_mouse: general
            .get("cameraparallaxmouseinfluence")
            .and_then(f32_of)
            .unwrap_or(0.0),
        bloom: bool_of(general.get("bloom"), false),
        user_props: Map::new(),
    }
}

/// 2D affine transform: x' = a*x + b*y + c ; y' = d*x + e*y + f
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub m: [f32; 6],
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
    };
    pub fn translate(x: f32, y: f32) -> Affine {
        Affine {
            m: [1.0, 0.0, x, 0.0, 1.0, y],
        }
    }
    pub fn scale(x: f32, y: f32) -> Affine {
        Affine {
            m: [x, 0.0, 0.0, 0.0, y, 0.0],
        }
    }
    pub fn rotate(rad: f32) -> Affine {
        let (s, c) = rad.sin_cos();
        Affine {
            m: [c, -s, 0.0, s, c, 0.0],
        }
    }
    /// self ∘ o  (apply `o` first, then `self`)
    pub fn mul(&self, o: &Affine) -> Affine {
        let a = &self.m;
        let b = &o.m;
        Affine {
            m: [
                a[0] * b[0] + a[1] * b[3],
                a[0] * b[1] + a[1] * b[4],
                a[0] * b[2] + a[1] * b[5] + a[2],
                a[3] * b[0] + a[4] * b[3],
                a[3] * b[1] + a[4] * b[4],
                a[3] * b[2] + a[4] * b[5] + a[5],
            ],
        }
    }
    pub fn inverse(&self) -> Option<Affine> {
        let [a, b, c, d, e, f] = self.m;
        let det = a * e - b * d;
        if det.abs() < 1e-12 {
            return None;
        }
        let (ia, ib, id, ie) = (e / det, -b / det, -d / det, a / det);
        Some(Affine {
            m: [ia, ib, -(ia * c + ib * f), id, ie, -(id * c + ie * f)],
        })
    }

    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.m[0] * x + self.m[1] * y + self.m[2],
            self.m[3] * x + self.m[4] * y + self.m[5],
        )
    }
}

impl Layer {
    pub fn local(&self) -> Affine {
        // WE: angles in radians; positive z rotates counter-clockwise in y-up scene space.
        Affine::translate(self.origin[0], self.origin[1])
            .mul(&Affine::rotate(self.angles[2]))
            .mul(&Affine::scale(self.scale[0], self.scale[1]))
    }
}

impl SceneDesc {
    /// World transform for a layer (walks the parent chain, cycle-safe).
    pub fn world(&self, idx: usize) -> Affine {
        let mut t = self.layers[idx].local();
        let mut cur = self.layers[idx].parent;
        let mut guard = 0;
        while let Some(pid) = cur {
            guard += 1;
            if guard > 64 {
                break;
            }
            match self.layers.iter().find(|l| l.id == pid) {
                Some(p) => {
                    t = p.local().mul(&t);
                    cur = p.parent;
                }
                None => break,
            }
        }
        t
    }

    /// Layers that are actually drawn in Stage 2 (visible image/solid layers).
    pub fn drawable(&self) -> impl Iterator<Item = (usize, &Layer)> {
        self.layers
            .iter()
            .enumerate()
            .filter(|(_, l)| l.visible && l.kind != LayerKind::Compose)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vfs_with(files: &[(&str, &str)]) -> Vfs {
        let root = std::env::temp_dir().join(format!(
            "litewall-scene-{}-{}",
            std::process::id(),
            files.len()
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (p, c) in files {
            let path = root.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, c).unwrap();
        }
        Vfs::new(Some(&root), None, None)
    }

    #[test]
    fn nested_visibility() {
        let s = parse_scene(
            &json!({"objects":[
                {"id":1,"parent":2,"particle":"snow"},
                {"id":2,"parent":3}, {"id":3,"visible":false},
                {"id":4,"parent":5,"particle":"rain"}, {"id":5},
                {"id":6,"parent":7,"particle":"light"}, {"id":7,"parent":6}
            ]}),
            &Vfs::new(None, None, None),
        );
        assert_eq!(s.drawable().map(|(_, l)| l.id).collect::<Vec<_>>(), [4, 6]);
    }

    #[test]
    fn malformed_scene_defaults() {
        assert_eq!(f32_of(&json!("NaN")), None);
        assert_eq!(f32_of(&json!(1e100)), None);
        assert_eq!(vecn(Some(&json!("1 inf -2")), [9.0; 3]), [1.0, 9.0, -2.0]);
        assert_eq!(vecn(Some(&json!(1e100)), [9.0; 2]), [9.0; 2]);
        assert!(bool_of(Some(&json!("unexpected")), true));
        assert!(!bool_of(Some(&json!("false")), true));
    }

    #[test]
    fn helpers() {
        assert_eq!(
            vecn::<3>(Some(&json!("1 2.5 -3")), [0.0; 3]),
            [1.0, 2.5, -3.0]
        );
        assert_eq!(
            vecn::<3>(Some(&json!({"user":"x","value":"4 5"})), [9.0; 3]),
            [4.0, 5.0, 9.0]
        );
        assert_eq!(vecn::<2>(Some(&json!([1, 2])), [0.0; 2]), [1.0, 2.0]);
        assert!(!bool_of(Some(&json!({"user":"show","value":false})), true));
        assert_eq!(BlendMode::parse(Some("additive")), BlendMode::Additive);
        assert_eq!(BlendMode::parse(Some("normal")), BlendMode::Opaque);
        assert_eq!(BlendMode::parse(None), BlendMode::Translucent);
    }

    #[test]
    fn parse_basic_scene() {
        let vfs = vfs_with(&[
            (
                "models/bg.json",
                r#"{"autosize":true,"material":"materials/bg.json"}"#,
            ),
            (
                "materials/bg.json",
                r#"{"passes":[{"blending":"translucent","shader":"genericimage2","textures":["bg"]}]}"#,
            ),
        ]);
        let scene = json!({
            "general": {"clearcolor": "0.7 0.7 0.7", "orthogonalprojection": {"width": 3840, "height": 2160}, "cameraparallax": true},
            "objects": [
                {"id": 1, "name": "Background", "image": "models/bg.json", "origin": "1920 1080 0", "scale": "1.2 1.2 1", "size": "3840 2160",
                 "effects": [{"file": "effects/waterwaves/effect.json", "passes": [{"constantshadervalues": {"speed": 0.5}, "textures": [null, "util/white"]}]}]},
                {"id": 2, "name": "Snow", "particle": "particles/snow.json"},
                {"id": 3, "name": "Clock", "text": {"value": "12:00"}},
                {"id": 4, "name": "Missing", "image": "models/nope.json"},
                {"id": 5, "name": "Hidden", "image": "models/bg.json", "visible": {"user": "x", "value": false}},
            ]
        });
        let mut s = parse_scene(&scene, &vfs);
        assert_eq!((s.width, s.height), (3840.0, 2160.0));
        assert_eq!(s.clear, [0.7, 0.7, 0.7]);
        assert!(s.camera_parallax);
        assert_eq!(s.layers.len(), 3);
        assert_eq!(s.layers[1].kind, LayerKind::Particle);
        assert_eq!(s.layers[1].particle.as_deref(), Some("particles/snow.json"));
        s.layers.remove(1);
        let bg = &s.layers[0];
        assert_eq!(bg.texture.as_deref(), Some("bg"));
        assert_eq!(bg.kind, LayerKind::Image);
        assert_eq!(bg.size, [3840.0, 2160.0]);
        assert_eq!(bg.scale, [1.2, 1.2, 1.0]);
        assert_eq!(bg.effects.len(), 1);
        assert_eq!(
            bg.effects[0].passes[0].textures,
            vec![None, Some("util/white".to_string())]
        );
        assert!(!s.layers[1].visible);
        assert_eq!(s.drawable().count(), 1);
        assert_eq!(s.skipped.len(), 2, "{:?}", s.skipped);
    }

    #[test]
    fn parent_transforms() {
        let vfs = vfs_with(&[]);
        let scene = json!({"objects": [
            {"id": 10, "name": "group", "origin": "100 100 0", "angles": "0 0 1.5707964", "scale": "2 2 1"},
        ]});
        let mut s = parse_scene(&scene, &vfs);
        let mut child = s.layers[0].clone();
        child.id = 11;
        child.parent = Some(10);
        child.origin = [10.0, 0.0, 0.0];
        child.angles = [0.0; 3];
        child.scale = [1.0; 3];
        s.layers.push(child);
        let w = s.world(1);
        let (x, y) = w.apply(0.0, 0.0);
        // child at (10,0) in parent space → scaled x2 → rotated 90° → (0,20) → +100,100
        assert!(
            (x - 100.0).abs() < 1e-3 && (y - 120.0).abs() < 1e-3,
            "{x},{y}"
        );
    }

    #[test]
    fn user_properties_resolve() {
        let props: Map<String, Value> = serde_json::from_value(json!({
            "style": {"type": "combo", "value": 1},
            "tint": {"type": "color", "value": "1 0 0"}
        }))
        .unwrap();
        let mut scene = json!({"objects": [
            {"name": "a", "visible": {"user": {"name": "style", "condition": "0"}, "value": true}},
            {"name": "b", "visible": {"user": {"name": "style", "condition": "1"}, "value": false}},
            {"name": "c", "color": {"user": "tint", "value": "1 1 1"}},
            {"name": "d", "color": {"user": "missing", "value": "0 1 0"}}
        ]});
        resolve_user_properties(&mut scene, &props);
        let o = &scene["objects"];
        assert_eq!(o[0]["visible"], json!(false));
        assert_eq!(o[1]["visible"], json!(true));
        assert_eq!(o[2]["color"], json!("1 0 0"));
        assert_eq!(o[3]["color"], json!("0 1 0"));
    }

    #[test]
    fn timeline_animation_evaluates() {
        let ob = json!({
            "alpha": {"animation": {"c0": [
                {"frame": 0, "value": 0, "front": {"x": 1, "y": 0}, "back": {"x": -1, "y": 0}},
                {"frame": 10, "value": 1, "front": {"x": 1, "y": 0}, "back": {"x": -1, "y": 0}}
            ], "options": {"fps": 10, "length": 20, "mode": "loop"}}, "value": 1.0},
            "origin": {"animation": {"c0": [{"frame": 0, "value": 0}, {"frame": 10, "value": 100}],
                "c1": [], "c2": [], "options": {"fps": 10, "length": 10, "mode": "mirror"}, "relative": true},
                "value": "50 60 0"}
        });
        let a = parse_anims(&ob);
        assert_eq!(a.len(), 2);
        let alpha = a.iter().find(|x| x.prop == AnimProp::Alpha).unwrap();
        assert!(alpha.eval(0.0)[0].abs() < 1e-5);
        assert!((alpha.eval(0.5)[0] - 0.5).abs() < 1e-3); // smooth step midpoint
        assert!((alpha.eval(1.5)[0] - 1.0).abs() < 1e-5); // held after last key
        assert!(alpha.eval(2.0)[0].abs() < 1e-5); // looped
        let o = a.iter().find(|x| x.prop == AnimProp::Origin).unwrap();
        assert_eq!(o.eval(0.0), [50.0, 60.0, 0.0]);
        let mid = o.eval(1.5); // mirror: frame 15 -> 5
        assert!(mid[0] > 50.0 && mid[0] < 150.0 && mid[1] == 60.0);
    }

    #[test]
    fn affine_inverse_roundtrip() {
        let m = Affine::translate(3.0, -2.0)
            .mul(&Affine::rotate(0.7))
            .mul(&Affine::scale(2.0, 0.5));
        let inv = m.inverse().unwrap();
        let (x, y) = m.apply(5.0, 7.0);
        let (a, b) = inv.apply(x, y);
        assert!((a - 5.0).abs() < 1e-4 && (b - 7.0).abs() < 1e-4);
        assert!(Affine::scale(0.0, 1.0).inverse().is_none());
    }

    #[test]
    fn parent_cycle_does_not_hang() {
        let vfs = vfs_with(&[]);
        let scene = json!({"objects": [
            {"id": 1, "name": "a", "parent": 2},
            {"id": 2, "name": "b", "parent": 1},
        ]});
        let s = parse_scene(&scene, &vfs);
        let _ = s.world(0);
    }
}
