//! Wallpaper Engine shader loading + GLSL-dialect → GLSL 3.30 translation (Linux build).
//!
//! The Windows build translates WE's GLSL/HLSL hybrid to HLSL. Here we:
//!  1. inline `#include`s and collect `// [COMBO]` declarations and uniform annotations
//!     (shared with the Windows file),
//!  2. resolve `#if`s with the combo values ([`super::glsl_pp`]),
//!  3. hoist declarations, turn attributes into values generated from `gl_VertexID`, link
//!     varyings by name with the widest type either stage declares, map HLSL-isms (`mul`,
//!     `frac`, `saturate`, `texSample2D`, ...) to GLSL, and wrap `main()`,
//!  4. compile/link and reflect the active uniforms so they can be set by name.
//! Anything that fails is reported and the pass is skipped by the caller.
//!
//! Matrices: Windows compiles HLSL with row-major packing over row-major uniform data. Uploading
//! the same data untransposed makes every GLSL matrix the transpose, so `mul(a, b)` becomes
//! `b * a`; indexing, constructors, `transpose` and `inverse` then all agree with the HLSL build.

use super::glsl_pp;
use crate::gfx::Gfx;
use glow::HasContext;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub struct ComboDecl {
    pub combo: String,
    pub default: i32,
    pub material: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UniformDecl {
    pub ty: String,
    pub name: String,
    pub annotation: Option<Value>,
}

impl UniformDecl {
    pub fn material_key(&self) -> Option<&str> {
        self.annotation.as_ref()?.get("material")?.as_str()
    }
    pub fn label(&self) -> Option<&str> {
        self.annotation.as_ref()?.get("label")?.as_str()
    }
    pub fn default_value(&self) -> Option<&Value> {
        self.annotation.as_ref()?.get("default")
    }
    /// Texture uniforms can enable a combo when bound (`"combo":"MASK"`).
    pub fn combo(&self) -> Option<&str> {
        self.annotation.as_ref()?.get("combo")?.as_str()
    }
    /// Default texture name for samplers (`"default":"util/noise"`).
    pub fn default_texture(&self) -> Option<&str> {
        self.annotation.as_ref()?.get("default")?.as_str()
    }
}

/// Inline `#include "x"` recursively using `lookup(path)` → source.
pub fn inline_includes(
    src: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    depth: u32,
    seen: &mut BTreeSet<String>,
) -> Result<String, String> {
    if depth > 16 {
        return Err("include depth exceeded".into());
    }
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("#include") {
            let name = rest
                .trim()
                .trim_matches(|c| c == '"' || c == '<' || c == '>')
                .to_string();
            if !seen.insert(name.clone()) {
                continue; // include guard
            }
            let inc = lookup(&format!("shaders/{name}"))
                .ok_or_else(|| format!("missing include {name}"))?;
            out.push_str(&inline_includes(&inc, lookup, depth + 1, seen)?);
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Parse `// [COMBO] {...}` lines and uniform declarations (with trailing JSON comments).
pub fn scan_declarations(src: &str) -> (Vec<ComboDecl>, Vec<UniformDecl>) {
    let mut combos = Vec::new();
    let mut uniforms = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if let Some(rest) = t
            .strip_prefix("// [COMBO]")
            .or_else(|| t.strip_prefix("// [COMBO_OFF]"))
        {
            if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
                if let Some(c) = v.get("combo").and_then(|c| c.as_str()) {
                    combos.push(ComboDecl {
                        combo: c.to_string(),
                        default: v.get("default").and_then(|d| d.as_i64()).unwrap_or(0) as i32,
                        material: v.get("material").and_then(|m| m.as_str()).map(String::from),
                    });
                }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("uniform ") {
            let (decl, comment) = match rest.find("//") {
                Some(i) => (&rest[..i], Some(rest[i + 2..].trim())),
                None => (rest, None),
            };
            let decl = decl.trim().trim_end_matches(';').trim();
            let mut parts = decl.split_whitespace();
            let (Some(ty), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            let name = name
                .split('[')
                .next()
                .unwrap_or(name)
                .trim_end_matches(';')
                .to_string();
            let annotation = comment.and_then(|c| serde_json::from_str::<Value>(c).ok());
            if !uniforms.iter().any(|u: &UniformDecl| u.name == name) {
                uniforms.push(UniformDecl {
                    ty: ty.to_string(),
                    name,
                    annotation,
                });
            }
        }
    }
    (combos, uniforms)
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn split_array(name: &str) -> (String, u32) {
    match name.find('[') {
        Some(i) => (
            name[..i].to_string(),
            name[i + 1..]
                .trim_end_matches(']')
                .trim()
                .parse()
                .unwrap_or(1),
        ),
        None => (name.to_string(), 1),
    }
}

fn replace_ident(src: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let f = from.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(f)
            && (i == 0 || !is_ident(b[i - 1] as char))
            && (i + f.len() >= b.len() || !is_ident(b[i + f.len()] as char))
        {
            out.push_str(to);
            i += f.len();
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub struct ShaderSource {
    pub vert: String,
    pub frag: String,
    pub combos: Vec<ComboDecl>,
    pub uniforms: Vec<UniformDecl>,
}

/// Load `shaders/<name>.vert/.frag` with includes inlined.
pub fn load_source(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &str,
) -> Result<ShaderSource, String> {
    let vert_raw = lookup(&format!("shaders/{name}.vert"))
        .ok_or_else(|| format!("missing shaders/{name}.vert"))?;
    let frag_raw = lookup(&format!("shaders/{name}.frag"))
        .ok_or_else(|| format!("missing shaders/{name}.frag"))?;
    let vert = inline_includes(&vert_raw, lookup, 0, &mut BTreeSet::new())?;
    let frag = inline_includes(&frag_raw, lookup, 0, &mut BTreeSet::new())?;
    let (mut combos, mut uniforms) = scan_declarations(&vert);
    let (c2, u2) = scan_declarations(&frag);
    for c in c2 {
        if !combos.iter().any(|x| x.combo == c.combo) {
            combos.push(c);
        }
    }
    for u in u2 {
        if !uniforms.iter().any(|x| x.name == u.name) {
            uniforms.push(u);
        }
    }
    Ok(ShaderSource {
        vert,
        frag,
        combos,
        uniforms,
    })
}

/// Uniform values by name (floats; matrices row-major).
pub type Uniforms = HashMap<String, Vec<f32>>;

pub fn value_to_floats(v: &Value) -> Option<Vec<f32>> {
    match super::scene::val(v) {
        Value::Number(n) => Some(vec![n.as_f64()? as f32]),
        Value::Bool(b) => Some(vec![if *b { 1.0 } else { 0.0 }]),
        Value::String(s) => {
            let v: Vec<f32> = s
                .split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect();
            (!v.is_empty()).then_some(v)
        }
        Value::Array(a) => Some(
            a.iter()
                .filter_map(|x| x.as_f64().map(|f| f as f32))
                .collect(),
        ),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Pixel,
}

/// One interpolated value shared between the stages: interface type and array length
/// (the widest declaration of either stage).
pub type VaryingSlots = BTreeMap<String, (String, u32)>;

#[derive(Clone, Debug, Default)]
pub struct Translated {
    pub glsl: String,
    /// (type, name, array_len) of this stage's own varyings.
    pub varyings: Vec<(String, String, u32)>,
    pub attributes: Vec<(String, String)>,
    /// sampler uniform name → texture unit
    pub samplers: BTreeMap<String, u32>,
}

/// GLSL spellings for the HLSL-flavoured names WE shaders use (from the engine's own prelude).
/// A name the shader defines itself (macro or function) is left alone.
const COMPAT: &[(&str, &str)] = &[
    ("float2", "#define float2 vec2"),
    ("float3", "#define float3 vec3"),
    ("float4", "#define float4 vec4"),
    ("float2x2", "#define float2x2 mat2"),
    ("float3x3", "#define float3x3 mat3"),
    ("float4x4", "#define float4x4 mat4"),
    ("int2", "#define int2 ivec2"),
    ("int3", "#define int3 ivec3"),
    ("int4", "#define int4 ivec4"),
    ("uint2", "#define uint2 uvec2"),
    ("uint3", "#define uint3 uvec3"),
    ("uint4", "#define uint4 uvec4"),
    ("half", "#define half float"),
    ("half2", "#define half2 vec2"),
    ("half3", "#define half3 vec3"),
    ("half4", "#define half4 vec4"),
    ("frac", "#define frac fract"),
    ("lerp", "#define lerp mix"),
    ("saturate", "#define saturate(x) clamp((x), 0.0, 1.0)"),
    ("rsqrt", "#define rsqrt inversesqrt"),
    ("atan2", "#define atan2(y, x) atan((y), (x))"),
    ("ddx", "#define ddx dFdx"),
    ("ddy", "#define ddy dFdy"),
    // HLSL compiled with row-major packing over row-major data == GLSL over the same data
    // uploaded untransposed, with the operands swapped.
    ("mul", "#define mul(a, b) ((b) * (a))"),
    ("fmod", "#define fmod(x, y) ((x) - (y) * trunc((x) / (y)))"),
    ("log10", "#define log10(x) (log(x) * 0.4342944819032518)"),
    ("CAST2", "#define CAST2(x) vec2(x)"),
    ("CAST3", "#define CAST3(x) vec3(x)"),
    ("CAST4", "#define CAST4(x) vec4(x)"),
    ("CAST3X3", "#define CAST3X3(x) mat3(x)"),
    (
        "texSample2D",
        "#define texSample2D(t, uv) texture((t), (uv))",
    ),
    (
        "texSample2DLod",
        "#define texSample2DLod(t, uv, l) textureLod((t), (uv), (l))",
    ),
    ("texture2D", "#define texture2D(t, uv) texture((t), (uv))"),
    (
        "texture2DLod",
        "#define texture2DLod(t, uv, l) textureLod((t), (uv), (l))",
    ),
];

/// Does `src` define `name` as a macro or a function?
fn defines_name(src: &str, name: &str) -> bool {
    src.lines().any(|l| {
        let t = l.trim();
        if let Some(r) = t.strip_prefix("#define") {
            let r = r.trim_start();
            return r.starts_with(name)
                && r[name.len()..].chars().next().is_none_or(|c| !is_ident(c));
        }
        // `<type> name(` / `<type> name (` that is not a call
        let mut it = t.split_whitespace();
        let (Some(ty), Some(rest)) = (it.next(), it.next()) else {
            return false;
        };
        if !ty.chars().all(is_ident) || ty == "return" || ty == "else" {
            return false;
        }
        let rest_full = &t[t.find(rest).unwrap_or(0)..];
        rest_full.starts_with(name)
            && rest_full[name.len()..].trim_start().starts_with('(')
            && !t.ends_with(';')
    })
}

fn dims(ty: &str) -> u32 {
    match ty {
        "float" | "int" | "uint" | "bool" => 1,
        t if t.ends_with('2') => 2,
        t if t.ends_with('3') => 3,
        t if t.ends_with('4') => 4,
        _ => 0,
    }
}

fn kind(ty: &str) -> char {
    match ty {
        "float" => 'f',
        "int" => 'i',
        "uint" => 'u',
        "bool" => 'b',
        t if t.starts_with("vec") => 'f',
        t => t.chars().next().unwrap_or('f'),
    }
}

/// Convert `expr` of type `from` to type `to` (vectors widen with zeros, narrow by swizzle).
fn convert(expr: &str, from: &str, to: &str) -> String {
    if from == to {
        return expr.to_string();
    }
    let (f, t) = (dims(from), dims(to));
    if f == 0 || t == 0 {
        return format!("{to}({expr})");
    }
    if t < f {
        let e = format!("({expr}).{}", &"xyzw"[..t as usize]);
        return if kind(from) == kind(to) {
            e
        } else {
            format!("{to}({e})")
        };
    }
    if t == f {
        return format!("{to}({expr})");
    }
    let zeros = (f..t).map(|_| "0").collect::<Vec<_>>().join(", ");
    format!("{to}({expr}, {zeros})")
}

fn varying_decl(line: &str) -> Option<(String, String, u32)> {
    let rest = line.trim().strip_prefix("varying ")?;
    let rest = rest
        .replace(" [ ", "[")
        .replace(" [", "[")
        .replace("[ ", "[")
        .replace(" ]", "]");
    let toks: Vec<&str> = rest
        .trim()
        .trim_end_matches(';')
        .trim()
        .split_whitespace()
        .collect();
    if toks.len() < 2 {
        return None;
    }
    let (base, cnt) = split_array(toks[toks.len() - 1].trim_end_matches(';'));
    Some((toks[toks.len() - 2].to_string(), base, cnt))
}

/// Collect the varyings of both stages; each gets the widest type either stage declares.
pub fn varying_slots(stages: &[&str]) -> VaryingSlots {
    let mut slots = VaryingSlots::new();
    for pre in stages {
        for line in pre.lines() {
            let Some((ty, base, cnt)) = varying_decl(line) else {
                continue;
            };
            let e = slots.entry(base).or_insert((ty.clone(), cnt));
            if dims(&ty) > dims(&e.0) {
                e.0 = ty;
            }
            e.1 = e.1.max(cnt);
        }
    }
    slots
}

/// `vec3 c = texSample2D(...);` is legal HLSL (implicit truncation), not GLSL: add a swizzle
/// when the right-hand side is exactly one sampling call.
fn fix_narrowing_samples(line: &str) -> String {
    let t = line.trim_start();
    let t2 = t.strip_prefix("const ").unwrap_or(t);
    let sw = if t2.starts_with("vec3 ") {
        ".xyz"
    } else if t2.starts_with("vec2 ") {
        ".xy"
    } else if t2.starts_with("float ") {
        ".x"
    } else {
        return line.to_string();
    };
    let Some(eq) = line.find('=') else {
        return line.to_string();
    };
    let rhs = line[eq + 1..].trim();
    if !(rhs.starts_with("texSample2D") || rhs.starts_with("texture")) || !rhs.ends_with(';') {
        return line.to_string();
    }
    let call = rhs.trim_end_matches(';').trim_end();
    let Some(open) = call.find('(') else {
        return line.to_string();
    };
    // The call's closing paren must be the last character.
    let mut depth = 0;
    for (i, c) in call.char_indices().skip(open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i != call.len() - 1 {
                    return line.to_string();
                }
            }
            _ => {}
        }
    }
    format!("{} {call}{sw};", &line[..=eq])
}

/// Translate a *preprocessed* WE shader to GLSL 3.30 core.
pub fn translate(pre: &str, stage: Stage, slots: &VaryingSlots) -> Translated {
    let mut t = Translated::default();
    let mut decls = String::new();
    let mut body = String::with_capacity(pre.len() + 1024);
    let mut next_extra_sampler = 8u32;
    for line in pre.lines() {
        let s = line.trim();
        if s.starts_with("#version")
            || s.starts_with("#extension")
            || s.starts_with("precision ")
            || s.starts_with("#line")
            || s.starts_with("#pragma")
        {
            continue;
        }
        if s.starts_with("#define") || s.starts_with("#undef") {
            decls.push_str(s);
            decls.push('\n');
            continue;
        }
        let decl = |kw: &str| -> Option<(String, String)> {
            let rest = s.strip_prefix(kw)?.trim().trim_end_matches(';').trim();
            let rest = rest
                .replace(" [ ", "[")
                .replace(" [", "[")
                .replace("[ ", "[")
                .replace(" ]", "]");
            let mut p = rest.split_whitespace();
            let ty = p.next()?.to_string();
            let name = p.next()?.trim_end_matches(';').to_string();
            Some((ty, name))
        };
        if let Some((ty, name)) = decl("attribute ") {
            decls.push_str(&format!("{ty} {name};\n"));
            t.attributes.push((ty, name));
            continue;
        }
        if let Some((ty, base, n)) = varying_decl(s) {
            let arr = if n > 1 {
                format!("[{n}]")
            } else {
                String::new()
            };
            if !t.varyings.iter().any(|(_, x, _)| *x == base) {
                decls.push_str(&format!("{ty} {base}{arr};\n"));
                t.varyings.push((ty, base, n));
            }
            continue;
        }
        if let Some((ty, name)) = decl("uniform ") {
            if ty.starts_with("sampler") {
                let digits: String = name
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let slot = if name.starts_with("g_Texture") && !digits.is_empty() {
                    digits.parse().unwrap_or(0)
                } else {
                    next_extra_sampler += 1;
                    next_extra_sampler - 1
                };
                if !t.samplers.contains_key(&name) {
                    decls.push_str(&format!("uniform sampler2D {name};\n"));
                    t.samplers.insert(name, slot);
                }
            } else {
                let rest = s.split("//").next().unwrap_or(s);
                decls.push_str(rest.trim());
                decls.push('\n');
            }
            continue;
        }
        let mut l = line.to_string();
        for a in ["[unroll]", "[loop]", "[branch]", "[flatten]", "[fastopt]"] {
            l = l.replace(a, "");
        }
        if let Some(i) = l.find("[unroll(") {
            if let Some(j) = l[i..].find(")]") {
                l.replace_range(i..i + j + 2, "");
            }
        }
        let tl = l.trim_start();
        if let Some(r) = tl.strip_prefix("static ") {
            l = r.to_string();
        }
        body.push_str(&fix_narrowing_samples(&l));
        body.push('\n');
    }
    let mut body = format!("{decls}\n{body}");
    body = replace_ident(&body, "main", "lw_glsl_main");
    // A shader's own `mod`/`inverse` would redefine GLSL built-ins: rename it (and its uses).
    let mut extra = String::new();
    if defines_name(&body, "mod") {
        body = replace_ident(&body, "mod", "lw_mod");
        if !body.contains("vec2 lw_mod") {
            for v in ["vec2", "vec3", "vec4"] {
                extra.push_str(&format!(
                    "{v} lw_mod({v} x, {v} y) {{ return x - y * floor(x / y); }}\n{v} lw_mod({v} x, float y) {{ return x - y * floor(x / y); }}\n"
                ));
            }
        }
    }
    if defines_name(&body, "inverse") {
        body = replace_ident(&body, "inverse", "lw_inverse");
    }
    if stage == Stage::Pixel {
        body = replace_ident(&body, "gl_FragColor", "lw_FragColor");
    }

    let mut h = String::from("#version 330 core\n");
    for (name, def) in COMPAT {
        if !defines_name(&body, name) {
            h.push_str(def);
            h.push('\n');
        }
    }
    let io = if stage == Stage::Vertex { "out" } else { "in" };
    for (name, (ty, cnt)) in slots {
        let flat = if ty.starts_with('i') || ty.starts_with('u') || ty == "int" {
            "flat "
        } else {
            ""
        };
        if ty == "float" && *cnt > 8 {
            h.push_str(&format!("{io} vec4 lw_v_{name}[{}];\n", cnt.div_ceil(4)));
        } else if *cnt > 1 {
            h.push_str(&format!("{flat}{io} {ty} lw_v_{name}[{cnt}];\n"));
        } else {
            h.push_str(&format!("{flat}{io} {ty} lw_v_{name};\n"));
        }
    }
    if stage == Stage::Pixel {
        h.push_str("out vec4 lw_FragColor;\n");
    }
    // Insert our own helpers after the shader's macros (they may use its types).
    h.push_str(&extra);
    h.push_str(&body);
    h.push_str("\nvoid main() {\n");
    let copy = |own_ty: &str, name: &str, own_n: u32, out_dir: bool| -> String {
        let (ity, icnt) = slots
            .get(name)
            .cloned()
            .unwrap_or((own_ty.to_string(), own_n));
        let mut s = String::new();
        if ity == "float" && icnt > 8 {
            for k in 0..own_n.min(icnt) {
                let (r, lane) = (k / 4, k % 4);
                if out_dir {
                    s.push_str(&format!("    lw_v_{name}[{r}][{lane}] = {name}[{k}];\n"));
                } else {
                    s.push_str(&format!("    {name}[{k}] = lw_v_{name}[{r}][{lane}];\n"));
                }
            }
        } else if icnt > 1 || own_n > 1 {
            for k in 0..own_n.min(icnt) {
                if out_dir {
                    s.push_str(&format!(
                        "    lw_v_{name}[{k}] = {};\n",
                        convert(&format!("{name}[{k}]"), own_ty, &ity)
                    ));
                } else {
                    s.push_str(&format!(
                        "    {name}[{k}] = {};\n",
                        convert(&format!("lw_v_{name}[{k}]"), &ity, own_ty)
                    ));
                }
            }
        } else if out_dir {
            s.push_str(&format!(
                "    lw_v_{name} = {};\n",
                convert(name, own_ty, &ity)
            ));
        } else {
            s.push_str(&format!(
                "    {name} = {};\n",
                convert(&format!("lw_v_{name}"), &ity, own_ty)
            ));
        }
        s
    };
    match stage {
        Stage::Vertex => {
            h.push_str("    vec2 lw_c = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));\n");
            for (ty, name) in &t.attributes {
                let init = match name.as_str() {
                    "a_Position" => "vec4(lw_c.x * 2.0 - 1.0, 1.0 - lw_c.y * 2.0, 0.0, 1.0)",
                    "a_TexCoord" | "a_TexCoordVec4" => "vec4(lw_c.x, lw_c.y, lw_c.x, lw_c.y)",
                    "a_Color" => "vec4(1.0, 1.0, 1.0, 1.0)",
                    "a_Normal" => "vec4(0.0, 0.0, 1.0, 0.0)",
                    _ => "vec4(0.0, 0.0, 0.0, 0.0)",
                };
                h.push_str(&format!("    {name} = {};\n", convert(init, "vec4", ty)));
            }
            h.push_str("    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);\n");
            h.push_str("    lw_glsl_main();\n");
            for (ty, name, n) in &t.varyings {
                h.push_str(&copy(ty, name, *n, true));
            }
            // Render targets keep D3D's row order (row 0 = top).
            h.push_str("    gl_Position.y = -gl_Position.y;\n}\n");
        }
        Stage::Pixel => {
            for (ty, name, n) in &t.varyings {
                h.push_str(&copy(ty, name, *n, false));
            }
            h.push_str("    lw_FragColor = vec4(0.0, 0.0, 0.0, 1.0);\n    lw_glsl_main();\n}\n");
        }
    }
    t.glsl = h;
    t
}

/// An active uniform of a linked program.
struct ActiveUniform {
    name: String,
    loc: glow::UniformLocation,
    ty: u32,
    size: i32,
}

/// A compiled WE material pass (vertex + fragment shader pair).
pub struct Program {
    pub name: String,
    gl: Rc<glow::Context>,
    pub prog: glow::Program,
    active: Vec<ActiveUniform>,
    pub uniforms: Vec<UniformDecl>,
    pub samplers: BTreeMap<String, u32>,
    pub combos: BTreeMap<String, i32>,
}

impl Drop for Program {
    fn drop(&mut self) {
        unsafe { self.gl.delete_program(self.prog) };
    }
}

pub fn build_program(
    gfx: &Gfx,
    name: &str,
    src: &ShaderSource,
    combos: &BTreeMap<String, i32>,
) -> Result<Program, String> {
    let vpre = glsl_pp::preprocess(&src.vert, combos).map_err(|e| format!("{name}.vert: {e}"))?;
    let fpre = glsl_pp::preprocess(&src.frag, combos).map_err(|e| format!("{name}.frag: {e}"))?;
    let slots = varying_slots(&[&vpre, &fpre]);
    let vt = translate(&vpre, Stage::Vertex, &slots);
    let ft = translate(&fpre, Stage::Pixel, &slots);
    let gl = gfx.gl.clone();
    let prog = crate::gfx::compile_program(&gl, name, &vt.glsl, &ft.glsl)?;
    let mut samplers = vt.samplers.clone();
    samplers.extend(ft.samplers.clone());
    let mut active = Vec::new();
    unsafe {
        gl.use_program(Some(prog));
        for i in 0..gl.get_active_uniforms(prog) {
            let Some(u) = gl.get_active_uniform(prog, i) else {
                continue;
            };
            let Some(loc) = gl.get_uniform_location(prog, &u.name) else {
                continue;
            };
            let base = u.name.trim_end_matches("[0]").to_string();
            if let Some(unit) = samplers.get(&base) {
                gl.uniform_1_i32(Some(&loc), *unit as i32);
                continue;
            }
            active.push(ActiveUniform {
                name: base,
                loc,
                ty: u.utype,
                size: u.size,
            });
        }
        gl.use_program(None);
    }
    Ok(Program {
        name: name.to_string(),
        gl,
        prog,
        active,
        uniforms: src.uniforms.clone(),
        samplers,
        combos: combos.clone(),
    })
}

/// (components per element, matrix columns) for a GL uniform type; None = not a float uniform.
fn float_shape(ty: u32) -> Option<(usize, usize)> {
    Some(match ty {
        glow::FLOAT => (1, 0),
        glow::FLOAT_VEC2 => (2, 0),
        glow::FLOAT_VEC3 => (3, 0),
        glow::FLOAT_VEC4 => (4, 0),
        glow::FLOAT_MAT2 => (4, 2),
        glow::FLOAT_MAT3 => (9, 3),
        glow::FLOAT_MAT4 => (16, 4),
        _ => return None,
    })
}

fn int_comps(ty: u32) -> Option<usize> {
    Some(match ty {
        glow::INT | glow::BOOL | glow::UNSIGNED_INT => 1,
        glow::INT_VEC2 | glow::BOOL_VEC2 => 2,
        glow::INT_VEC3 | glow::BOOL_VEC3 => 3,
        glow::INT_VEC4 | glow::BOOL_VEC4 => 4,
        _ => return None,
    })
}

impl Program {
    /// Bind the program and set every active uniform found in `u` (by name).
    pub fn bind(&self, gfx: &Gfx, u: &Uniforms) {
        let gl = &gfx.gl;
        unsafe {
            gl.use_program(Some(self.prog));
            for a in &self.active {
                let Some(vals) = u.get(&a.name) else { continue };
                if vals.is_empty() {
                    continue;
                }
                let n = a.size.max(1) as usize;
                if let Some((comps, cols)) = float_shape(a.ty) {
                    let total = comps * n;
                    let data: Vec<f32> = if vals.len() == 1 && cols == 0 {
                        vec![vals[0]; total]
                    } else {
                        (0..total)
                            .map(|i| vals.get(i).copied().unwrap_or(0.0))
                            .collect()
                    };
                    let l = Some(&a.loc);
                    match (comps, cols) {
                        (1, _) => gl.uniform_1_f32_slice(l, &data),
                        (2, 0) => gl.uniform_2_f32_slice(l, &data),
                        (3, 0) => gl.uniform_3_f32_slice(l, &data),
                        (4, 0) => gl.uniform_4_f32_slice(l, &data),
                        (_, 2) => gl.uniform_matrix_2_f32_slice(l, false, &data),
                        (_, 3) => gl.uniform_matrix_3_f32_slice(l, false, &data),
                        _ => gl.uniform_matrix_4_f32_slice(l, false, &data),
                    }
                } else if let Some(comps) = int_comps(a.ty) {
                    let total = comps * n;
                    let data: Vec<i32> = if vals.len() == 1 {
                        vec![vals[0].round() as i32; total]
                    } else {
                        (0..total)
                            .map(|i| vals.get(i).map_or(0, |f| f.round() as i32))
                            .collect()
                    };
                    let l = Some(&a.loc);
                    match comps {
                        1 => gl.uniform_1_i32_slice(l, &data),
                        2 => gl.uniform_2_i32_slice(l, &data),
                        3 => gl.uniform_3_i32_slice(l, &data),
                        _ => gl.uniform_4_i32_slice(l, &data),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_and_combos() {
        let src = "// [COMBO] {\"material\":\"ui_x\",\"combo\":\"MODE\",\"type\":\"options\",\"default\":2}\n\
                   uniform float g_Speed; // {\"material\":\"speed\",\"label\":\"ui_speed\",\"default\":0.5}\n\
                   uniform sampler2D g_Texture1; // {\"combo\":\"MASK\",\"mode\":\"opacitymask\"}\n\
                   uniform vec4 g_Arr[4];\n";
        let (c, u) = scan_declarations(src);
        assert_eq!(
            c,
            vec![ComboDecl {
                combo: "MODE".into(),
                default: 2,
                material: Some("ui_x".into())
            }]
        );
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].material_key(), Some("speed"));
        assert_eq!(u[0].label(), Some("ui_speed"));
        assert_eq!(u[1].combo(), Some("MASK"));
        assert_eq!(u[2].name, "g_Arr");
    }

    #[test]
    fn includes_inline_once() {
        let lookup = |p: &str| match p {
            "shaders/a.h" => Some("#include \"b.h\"\nA".to_string()),
            "shaders/b.h" => Some("B".to_string()),
            _ => None,
        };
        let out = inline_includes(
            "#include \"a.h\"\n#include \"b.h\"\nMAIN",
            &lookup,
            0,
            &mut BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(out.matches('B').count(), 1);
        assert!(out.contains('A') && out.contains("MAIN"));
        assert!(inline_includes("#include \"zzz.h\"", &lookup, 0, &mut BTreeSet::new()).is_err());
    }

    fn pair(vert: &str, frag: &str) -> (String, String) {
        let defs = BTreeMap::new();
        let vpre = glsl_pp::preprocess(vert, &defs).unwrap();
        let fpre = glsl_pp::preprocess(frag, &defs).unwrap();
        let slots = varying_slots(&[&vpre, &fpre]);
        (
            translate(&vpre, Stage::Vertex, &slots).glsl,
            translate(&fpre, Stage::Pixel, &slots).glsl,
        )
    }

    #[test]
    fn varyings_widen_across_stages() {
        let (v, f) = pair(
            "attribute vec2 a_TexCoord;\nvarying vec4 v_TexCoord;\nvoid main() { v_TexCoord = a_TexCoord.xyxy; gl_Position = vec4(0); }",
            "varying vec2 v_TexCoord;\nvarying vec3 v_Only;\nvoid main() { gl_FragColor = vec4(v_TexCoord, 0, 1); }",
        );
        assert!(v.contains("out vec4 lw_v_v_TexCoord;"), "{v}");
        assert!(v.contains("out vec3 lw_v_v_Only;"), "{v}");
        assert!(f.contains("in vec4 lw_v_v_TexCoord;"), "{f}");
        assert!(f.contains("v_TexCoord = (lw_v_v_TexCoord).xy;"), "{f}");
        assert!(f.contains("lw_FragColor = vec4(v_TexCoord"), "{f}");
        assert!(v.contains("gl_Position.y = -gl_Position.y;"));
    }

    #[test]
    fn compat_macros_skip_shader_definitions() {
        let (_, f) = pair(
            "void main() {}",
            "#define saturate(x) clamp(x, 0., 1.)\nfloat lerp(float a, float b, float t) { return a; }\nvoid main() { gl_FragColor = vec4(frac(1.5)); }",
        );
        assert!(!f.contains("#define saturate(x) clamp((x)"));
        assert!(!f.contains("#define lerp mix"));
        assert!(f.contains("#define frac fract"));
    }

    #[test]
    fn narrowing_sample_gets_swizzle() {
        assert_eq!(
            fix_narrowing_samples("  vec3 c = texSample2D ( g_Texture0 , uv ) ;"),
            "  vec3 c = texSample2D ( g_Texture0 , uv ).xyz;"
        );
        assert_eq!(
            fix_narrowing_samples("vec3 c = texSample2D(a, b).rgb * 2.0;"),
            "vec3 c = texSample2D(a, b).rgb * 2.0;"
        );
    }

    /// Compile translated shaders with the real GL driver (llvmpipe in CI).
    #[test]
    fn translate_and_compile_minimal_pair() {
        std::env::set_var("LITEWALL_ALLOW_SOFTWARE", "1");
        let Ok(gfx) = Gfx::new() else {
            eprintln!("no GL; skipped");
            return;
        };
        let vert = "uniform mat4 g_ModelViewProjectionMatrix;\nattribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nvarying vec2 v_TexCoord;\n\
                    void main() { gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix); v_TexCoord = a_TexCoord; }\n";
        let frag = "// [COMBO] {\"combo\":\"MODE\",\"default\":1}\nuniform sampler2D g_Texture0;\nuniform sampler2D g_Mask;\nuniform float g_Time;\nuniform vec3 g_Tint;\nvarying vec2 v_TexCoord;\nconst float K = 2.0;\n\
                    #if MODE == 1\nfloat f(float x) { return saturate(frac(x)); }\n#else\nERROR\n#endif\n\
                    void main() { vec4 c = texSample2D(g_Texture0, v_TexCoord + vec2(mod(g_Time, 1.0), 0)); gl_FragColor = c * vec4(g_Tint, 1) * K * f(g_Time) * texSample2D(g_Mask, v_TexCoord).a; }\n";
        let src = ShaderSource {
            vert: vert.into(),
            frag: frag.into(),
            combos: vec![],
            uniforms: vec![],
        };
        let combos: BTreeMap<String, i32> = [("MODE".to_string(), 1)].into();
        let p = build_program(&gfx, "t", &src, &combos).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.samplers.get("g_Texture0"), Some(&0));
        assert_eq!(p.samplers.get("g_Mask"), Some(&8));
        let mut u = Uniforms::new();
        u.insert("g_Tint".into(), vec![1.0]);
        u.insert(
            "g_ModelViewProjectionMatrix".into(),
            (0..16).map(|i| i as f32).collect(),
        );
        p.bind(&gfx, &u);
    }
}
