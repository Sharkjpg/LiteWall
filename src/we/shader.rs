//! Wallpaper Engine shader loading + GLSL-dialect → HLSL translation.
//!
//! WE shaders are written in a GLSL/HLSL hybrid (GLSL types and `attribute`/`varying`/
//! `gl_FragColor`, HLSL-style `mul`/`frac`/`saturate`/`lerp`, plus `texSample2D`). We:
//!  1. inline `#include`s (preset files first, then `assets/shaders/`),
//!  2. collect `// [COMBO]` declarations and uniform JSON annotations,
//!  3. run the D3D preprocessor with the combo values (removes every `#if`),
//!  4. rewrite declarations (attributes/varyings → statics, samplers → Texture2D+SamplerState,
//!     uniforms → `$Globals` cbuffer), fix GLSL-only constructs, and wrap `main()` in
//!     D3D11 entry points,
//!  5. compile with D3DCompile and reflect `$Globals` so uniforms can be filled by name.
//! Anything that fails is reported and the pass is skipped by the caller.

use crate::gfx::{werr, Gfx};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use windows::core::{Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;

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

const PRELUDE: &str = r#"
#define vec2 float2
#define vec3 float3
#define vec4 float4
#define ivec2 int2
#define ivec3 int3
#define ivec4 int4
#define uvec2 uint2
#define uvec3 uint3
#define uvec4 uint4
#define bvec2 bool2
#define bvec3 bool3
#define bvec4 bool4
#define mat2 float2x2
#define mat3 float3x3
#define mat4 float4x4
#define mat3x4 float3x4
#define mat4x3 float4x3
#define fract frac
#define mix lerp
#define inversesqrt rsqrt
#define dFdx ddx
#define dFdy ddy
#define highp
#define mediump
#define lowp
#define texSample2D(t, uv) t.Sample(t##_lwS, (uv))
#define texSample2DLod(t, uv, l) t.SampleLevel(t##_lwS, (uv), (l))
#define texture2D(t, uv) t.Sample(t##_lwS, (uv))
#define CAST2(x) ((float2)(x))
#define CAST3(x) ((float3)(x))
#define CAST4(x) ((float4)(x))
#define CAST3X3(x) ((float3x3)(x))
#define mod lw_mod
#define atan lw_atan
#define lessThan(a, b) ((a) < (b))
#define greaterThan(a, b) ((a) > (b))
#ifndef LW_AUTHORED_SCALAR_MOD
float lw_mod(float x, float y) { return x - y * floor(x / y); }
#endif
float2 lw_mod(float2 x, float2 y) { return x - y * floor(x / y); }
float3 lw_mod(float3 x, float3 y) { return x - y * floor(x / y); }
float4 lw_mod(float4 x, float4 y) { return x - y * floor(x / y); }
float2 lw_mod(float2 x, float y) { return x - y * floor(x / y); }
float3 lw_mod(float3 x, float y) { return x - y * floor(x / y); }
float4 lw_mod(float4 x, float y) { return x - y * floor(x / y); }
float lw_atan(float y, float x) { return atan2(y, x); }
float2 lw_atan(float2 y, float2 x) { return atan2(y, x); }
float lw_atan(float y) { return atan2(y, 1.0); }
float2 lw_atan(float2 y) { return atan2(y, float2(1.0, 1.0)); }
#ifndef LW_HAS_INVERSE
float3x3 inverse(float3x3 m) {
    float3 a = m[0], b = m[1], c = m[2];
    float3 r0 = cross(b, c), r1 = cross(c, a), r2 = cross(a, b);
    float det = dot(a, r0);
    return transpose(float3x3(r0, r1, r2)) / det;
}
float2x2 inverse(float2x2 m) {
    return float2x2(m[1][1], -m[0][1], -m[1][0], m[0][0]) / (m[0][0] * m[1][1] - m[0][1] * m[1][0]);
}
#endif
"#;

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Rewrite GLSL single-argument vector constructors (`vec3(x)`) into HLSL casts.
pub fn fix_scalar_constructors(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let types = [
        "vec2", "vec3", "vec4", "ivec2", "ivec3", "ivec4", "float2", "float3", "float4",
    ];
    while i < b.len() {
        let mut matched = None;
        if i == 0 || !is_ident(b[i - 1]) {
            for t in types {
                let tl: Vec<char> = t.chars().collect();
                if b[i..].starts_with(&tl) {
                    let mut j = i + tl.len();
                    while j < b.len() && b[j] == ' ' {
                        j += 1;
                    }
                    if j < b.len()
                        && b[j] == '('
                        && (i + tl.len() >= b.len() || !is_ident(b[i + tl.len()]))
                    {
                        // find matching paren and count top-level commas
                        let mut depth = 0;
                        let mut commas = 0;
                        let mut k = j;
                        while k < b.len() {
                            match b[k] {
                                '(' => depth += 1,
                                ')' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                ',' if depth == 1 => commas += 1,
                                _ => {}
                            }
                            k += 1;
                        }
                        if k < b.len() && commas == 0 {
                            matched = Some((t, j, k));
                        }
                    }
                    break;
                }
            }
        }
        match matched {
            Some((t, open, close)) => {
                let inner: String = b[open + 1..close].iter().collect();
                let inner = fix_scalar_constructors(&inner);
                let ht = t.replace("ivec", "int").replace("vec", "float");
                out.push_str(&format!("(({ht})({inner}))"));
                i = close + 1;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Pixel,
}

#[derive(Clone, Debug, Default)]
pub struct Translated {
    pub hlsl: String,
    /// (type, name, array_len) of varyings in declaration order.
    pub varyings: Vec<(String, String, u32)>,
    pub attributes: Vec<(String, String)>,
    /// sampler uniform name → register slot
    pub samplers: BTreeMap<String, u32>,
}

/// One interpolated value shared between the stages: TEXCOORD slot, HLSL/GLSL type, array length.
pub type VaryingSlots = BTreeMap<String, (u32, String, u32)>;

/// Translate a *preprocessed* WE shader to HLSL. `varying_slots` lists every varying declared
/// by *either* stage. Both stages emit all of them in slot order: D3D11 links VS outputs to PS
/// inputs by register position, so a varying that only one stage declares would otherwise shift
/// every later one (garbage inputs, e.g. black screens from `cutout_vignette`).
pub fn translate(pre: &str, stage: Stage, varying_slots: &VaryingSlots) -> Translated {
    let mut t = Translated::default();
    let mut body = String::with_capacity(pre.len() + 1024);
    // Declarations are hoisted above everything else: WE includes often reference samplers and
    // uniforms that the including file declares later (GLSL tolerates this after inlining; HLSL not).
    let mut decls = String::new();
    let mut next_extra_sampler = 8u32;
    for line in pre.lines() {
        let s = line.trim();
        if s.starts_with("#version")
            || s.starts_with("#extension")
            || s.starts_with("precision ")
            || s.starts_with("#line")
        {
            continue;
        }
        let decl = |kw: &str| -> Option<(String, String)> {
            let rest = s.strip_prefix(kw)?.trim().trim_end_matches(';').trim();
            // D3DPreprocess re-tokenizes: "v [ 4 ]" → "v[4]".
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
            decls.push_str(&format!("static {ty} {name};\n"));
            t.attributes.push((ty, name));
            continue;
        }
        if let Some((ty, name)) = decl("varying ") {
            decls.push_str(&format!("static {ty} {name};\n"));
            let (base, n) = split_array(&name);
            if !t.varyings.iter().any(|(_, x, _)| *x == base) {
                t.varyings.push((ty, base, n));
            }
            continue;
        }
        if let Some((ty, name)) = decl("uniform ") {
            if ty == "sampler2D" || ty == "samplerCube" || ty == "sampler2DComparison" {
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
                decls.push_str(&format!("Texture2D {name} : register(t{slot});\nSamplerState {name}_lwS : register(s{slot});\n"));
                t.samplers.insert(name, slot);
            } else {
                // Keep array suffix etc: drop only the `uniform` keyword.
                let rest = s.strip_prefix("uniform ").unwrap();
                let rest = rest.split("//").next().unwrap_or(rest);
                decls.push_str(rest);
                decls.push('\n');
            }
            continue;
        }
        if s.starts_with("const ") && !line.starts_with(' ') && !line.starts_with('\t') {
            body.push_str("static ");
            body.push_str(s);
            body.push('\n');
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    let body = format!("{decls}\n{body}");
    // Rename GLSL main so we can wrap it.
    let body = replace_ident(&body, "main", "lw_glsl_main");
    let body = fix_scalar_constructors(&body);

    let mut h = String::new();
    if has_inverse_fn(&body) {
        h.push_str("#define LW_HAS_INVERSE 1\n");
    }
    // Keep author-defined scalar mod semantics without removing vector overloads.
    if body.lines().any(|line| {
        let Some((name, args)) = line.split_once('(') else {
            return false;
        };
        if !name.split_whitespace().eq(["float", "mod"]) {
            return false;
        }
        let Some((args, rest)) = args.split_once(')') else {
            return false;
        };
        !rest.trim_start().starts_with(';')
            && args
                .split(',')
                .map(|a| a.split_whitespace().next())
                .eq([Some("float"), Some("float")])
    }) {
        h.push_str("#define LW_AUTHORED_SCALAR_MOD 1\n");
    }
    h.push_str(PRELUDE);
    let uses_fragcoord = body.contains("gl_FragCoord");
    match stage {
        Stage::Vertex => {
            h.push_str("static float4 gl_Position;\n");
            h.push_str(&body);
            h.push_str("\nstruct LW_VSOut {\n    float4 lw_pos : SV_Position;\n");
            h.push_str(&varying_struct_members(&t.varyings, varying_slots));
            h.push_str("};\n");
            h.push_str("LW_VSOut lw_vs_main(uint lw_vid : SV_VertexID) {\n");
            h.push_str("    float2 lw_c = float2((float)(lw_vid & 1), (float)(lw_vid >> 1));\n");
            for (ty, name) in &t.attributes {
                let init = match name.as_str() {
                    "a_Position" => "float4(lw_c.x * 2.0 - 1.0, 1.0 - lw_c.y * 2.0, 0.0, 1.0)",
                    "a_TexCoord" | "a_TexCoordVec4" => "float4(lw_c.x, lw_c.y, lw_c.x, lw_c.y)",
                    "a_Color" => "float4(1.0, 1.0, 1.0, 1.0)",
                    "a_Normal" => "float4(0.0, 0.0, 1.0, 0.0)",
                    _ => "float4(0.0, 0.0, 0.0, 0.0)",
                };
                let n = match ty.as_str() {
                    "vec2" | "float2" => ".xy",
                    "vec3" | "float3" => ".xyz",
                    "float" => ".x",
                    _ => "",
                };
                h.push_str(&format!("    {name} = ({init}){n};\n"));
            }
            h.push_str("    lw_glsl_main();\n");
            h.push_str("    LW_VSOut o = (LW_VSOut)0;\n    o.lw_pos = gl_Position;\n");
            for (ty, name, count) in &t.varyings {
                if ty == "float" && *count == 32 {
                    for k in 0..32 {
                        let (reg, lane) = (k / 4, k % 4);
                        h.push_str(&format!("    o.{name}[{reg}][{lane}] = {name}[{k}];\n"));
                    }
                } else {
                    h.push_str(&format!("    o.{name} = {name};\n"));
                }
            }
            h.push_str("    return o;\n}\n");
        }
        Stage::Pixel => {
            h.push_str("static float4 gl_FragColor;\n");
            if uses_fragcoord {
                h.push_str("static float4 gl_FragCoord;\n");
            }
            h.push_str(&body);
            h.push_str("\nstruct LW_PSIn {\n    float4 lw_pos : SV_Position;\n");
            h.push_str(&varying_struct_members(&t.varyings, varying_slots));
            h.push_str("};\n");
            h.push_str("float4 lw_ps_main(LW_PSIn i) : SV_Target {\n");
            if uses_fragcoord {
                h.push_str("    gl_FragCoord = i.lw_pos;\n");
            }
            for (ty, name, count) in &t.varyings {
                if ty == "float" && *count == 32 {
                    for k in 0..32 {
                        let (reg, lane) = (k / 4, k % 4);
                        h.push_str(&format!("    {name}[{k}] = i.{name}[{reg}][{lane}];\n"));
                    }
                } else {
                    h.push_str(&format!("    {name} = i.{name};\n"));
                }
            }
            h.push_str("    gl_FragColor = float4(0.0, 0.0, 0.0, 1.0);\n    lw_glsl_main();\n    return gl_FragColor;\n}\n");
        }
    }
    t.hlsl = h;
    t
}

/// Struct members for every shared varying, in slot order. Varyings this stage does not declare
/// still get a member (with a `lw_unused_` prefix) so the register layout matches the other stage.
fn varying_struct_members(own: &[(String, String, u32)], slots: &VaryingSlots) -> String {
    let mut all: Vec<(&String, &(u32, String, u32))> = slots.iter().collect();
    all.sort_by_key(|(_, (slot, _, _))| *slot);
    let mut out = String::new();
    for (name, (slot, ty, cnt)) in all {
        let (ty, cnt, member) = match own.iter().find(|(_, n, _)| n == name) {
            Some((t, n, c)) => (t.clone(), (*c).max(*cnt), n.clone()),
            None => (ty.clone(), *cnt, format!("lw_unused_{name}")),
        };
        // HLSL puts each scalar array element in a separate interpolator. Pack
        // the 32 spectrum bins into eight registers, preserving every component.
        if ty == "float" && cnt == 32 {
            out.push_str(&format!("    float4 {member}[8] : TEXCOORD{slot};\n"));
            continue;
        }
        let arr = if cnt > 1 {
            format!("[{cnt}]")
        } else {
            String::new()
        };
        out.push_str(&format!("    {ty} {member}{arr} : TEXCOORD{slot};\n"));
    }
    // Varyings missing from the slot table (should not happen) keep working, after the shared ones.
    let mut extra = slots.values().map(|(s, _, c)| s + c).max().unwrap_or(0);
    for (ty, name, n) in own {
        if !slots.contains_key(name) {
            let arr = if *n > 1 {
                format!("[{n}]")
            } else {
                String::new()
            };
            out.push_str(&format!("    {ty} {name}{arr} : TEXCOORD{extra};\n"));
            extra += (*n).max(1);
        }
    }
    out
}

/// Collect the varyings of both stages and assign shared TEXCOORD slots.
pub fn varying_slots(stages: &[&str]) -> VaryingSlots {
    let mut names: BTreeMap<String, (u32, String)> = BTreeMap::new();
    for pre in stages {
        for line in pre.lines() {
            let s = line.trim();
            if let Some(rest) = s.strip_prefix("varying ") {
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
                if toks.len() >= 2 {
                    let (base, cnt) = split_array(toks[toks.len() - 1].trim_end_matches(';'));
                    let ty = toks[toks.len() - 2].to_string();
                    let e = names.entry(base).or_insert((1, ty));
                    e.0 = e.0.max(cnt);
                }
            }
        }
    }
    let mut slots = VaryingSlots::new();
    let mut next = 0;
    for (n, (cnt, ty)) in names {
        let width = if ty == "float" && cnt == 32 { 8 } else { cnt };
        slots.insert(n, (next, ty, cnt));
        next += width;
    }
    slots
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

/// Does the shader define its own `inverse()` (e.g. common_perspective.h)?
fn has_inverse_fn(src: &str) -> bool {
    src.lines().any(|l| {
        let t = l.trim_start();
        (t.starts_with("mat3 ")
            || t.starts_with("mat2 ")
            || t.starts_with("mat4 ")
            || t.starts_with("float3x3 "))
            && (t.contains(" inverse(") || t.contains(" inverse ("))
    })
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

pub fn preprocess(
    src: &str,
    name: &str,
    defines: &BTreeMap<String, i32>,
) -> Result<String, String> {
    let mut macro_store: Vec<(std::ffi::CString, std::ffi::CString)> = defines
        .iter()
        .map(|(k, v)| {
            (
                std::ffi::CString::new(k.as_str()).unwrap(),
                std::ffi::CString::new(v.to_string()).unwrap(),
            )
        })
        .collect();
    // GLSL shaders may test for these.
    macro_store.push((
        std::ffi::CString::new("HLSL").unwrap(),
        std::ffi::CString::new("1").unwrap(),
    ));
    let mut macros: Vec<D3D_SHADER_MACRO> = macro_store
        .iter()
        .map(|(k, v)| D3D_SHADER_MACRO {
            Name: PCSTR(k.as_ptr() as *const u8),
            Definition: PCSTR(v.as_ptr() as *const u8),
        })
        .collect();
    macros.push(D3D_SHADER_MACRO::default());
    let name_c = std::ffi::CString::new(name).unwrap();
    let mut out: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let r = unsafe {
        D3DPreprocess(
            src.as_ptr() as *const _,
            src.len(),
            PCSTR(name_c.as_ptr() as *const u8),
            Some(macros.as_ptr()),
            None,
            &mut out,
            Some(&mut errs),
        )
    };
    let blob = |b: &ID3DBlob| unsafe {
        String::from_utf8_lossy(std::slice::from_raw_parts(
            b.GetBufferPointer() as *const u8,
            b.GetBufferSize(),
        ))
        .into_owned()
    };
    match r {
        Ok(()) => Ok(blob(out.as_ref().unwrap())
            .trim_end_matches('\0')
            .to_string()),
        Err(e) => Err(format!(
            "preprocess {name}: {e} {}",
            errs.map(|b| blob(&b)).unwrap_or_default()
        )),
    }
}

/// A `$Globals` variable inside a stage's constant buffer.
#[derive(Clone, Debug)]
pub struct CbVar {
    pub offset: u32,
    pub size: u32,
    pub rows: u32,
    pub cols: u32,
    pub elements: u32,
}

pub struct StageCb {
    pub size: u32,
    pub vars: HashMap<String, CbVar>,
    pub buffer: Option<ID3D11Buffer>,
}

fn reflect_globals(gfx: &Gfx, code: &[u8]) -> Result<StageCb, String> {
    unsafe {
        let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
        D3DReflect(
            code.as_ptr() as *const _,
            code.len(),
            &ID3D11ShaderReflection::IID,
            &mut raw,
        )
        .map_err(werr("D3DReflect"))?;
        let refl = ID3D11ShaderReflection::from_raw(raw);
        let mut desc = D3D11_SHADER_DESC::default();
        refl.GetDesc(&mut desc).map_err(werr("reflect desc"))?;
        let mut vars = HashMap::new();
        let mut size = 0;
        for i in 0..desc.ConstantBuffers {
            let Some(cb) = refl.GetConstantBufferByIndex(i) else {
                continue;
            };
            let mut cd = D3D11_SHADER_BUFFER_DESC::default();
            if cb.GetDesc(&mut cd).is_err() {
                continue;
            }
            let name = cd.Name.to_string().unwrap_or_default();
            if name != "$Globals" {
                continue;
            }
            size = cd.Size;
            for v in 0..cd.Variables {
                let Some(var) = cb.GetVariableByIndex(v) else {
                    continue;
                };
                let mut vd = D3D11_SHADER_VARIABLE_DESC::default();
                if var.GetDesc(&mut vd).is_err() {
                    continue;
                }
                let mut td = D3D11_SHADER_TYPE_DESC::default();
                if let Some(ty) = var.GetType() {
                    let _ = ty.GetDesc(&mut td);
                }
                vars.insert(
                    vd.Name.to_string().unwrap_or_default(),
                    CbVar {
                        offset: vd.StartOffset,
                        size: vd.Size,
                        rows: td.Rows.max(1),
                        cols: td.Columns.max(1),
                        elements: td.Elements,
                    },
                );
            }
        }
        let buffer = if size > 0 {
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: size.next_multiple_of(16),
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut b = None;
            gfx.device
                .CreateBuffer(&bd, None, Some(&mut b))
                .map_err(werr("CreateBuffer($Globals)"))?;
            b
        } else {
            None
        };
        Ok(StageCb { size, vars, buffer })
    }
}

fn compile_hlsl(src: &str, name: &str, entry: &str, target: &str) -> Result<Vec<u8>, String> {
    if let Some(dir) = std::env::var_os("LITEWALL_DUMP_HLSL") {
        let f = std::path::Path::new(&dir).join(format!("{}.hlsl", name.replace(['/', '\\'], "_")));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(f, src);
    }
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let name_c = std::ffi::CString::new(name).unwrap();
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let r = unsafe {
        D3DCompile(
            src.as_ptr() as *const _,
            src.len(),
            PCSTR(name_c.as_ptr() as *const u8),
            None,
            None,
            PCSTR(entry_c.as_ptr() as *const u8),
            PCSTR(target_c.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL1
                | D3DCOMPILE_PACK_MATRIX_ROW_MAJOR
                | D3DCOMPILE_ENABLE_BACKWARDS_COMPATIBILITY,
            0,
            &mut code,
            Some(&mut errs),
        )
    };
    let bytes = |b: &ID3DBlob| unsafe {
        std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
    };
    let msg = errs
        .map(|b| String::from_utf8_lossy(&bytes(&b)).into_owned())
        .unwrap_or_default();
    let msg = msg.trim_end_matches(['\0', '\r', '\n']);
    match r {
        Ok(()) => {
            if !msg.is_empty() {
                crate::warn!("compile {name}:{entry}: {msg}");
            }
            Ok(bytes(code.as_ref().unwrap()))
        }
        Err(e) => Err(format!("compile {name}:{entry} failed: {e} {msg}")),
    }
}

/// A compiled WE material pass (vertex + pixel shader pair).
pub struct Program {
    pub name: String,
    pub vs: ID3D11VertexShader,
    pub ps: ID3D11PixelShader,
    pub vs_cb: StageCb,
    pub ps_cb: StageCb,
    pub uniforms: Vec<UniformDecl>,
    pub samplers: BTreeMap<String, u32>,
    pub combos: BTreeMap<String, i32>,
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

pub fn build_program(
    gfx: &Gfx,
    name: &str,
    src: &ShaderSource,
    combos: &BTreeMap<String, i32>,
) -> Result<Program, String> {
    let vpre = preprocess(&src.vert, &format!("{name}.vert"), combos)?;
    let fpre = preprocess(&src.frag, &format!("{name}.frag"), combos)?;
    // Normalize only the known preprocessed signatures. Preserve compiler diagnostics
    // for other variants; never change the files in the asset or Workshop directories.
    let vpre = match name {
        "effects/fluidsimulation_clear" => {
            vpre.replace("pow ( u_Pressure ,", "pow ( abs(u_Pressure) ,")
        }
        "workshop/2799421411/effects/audio_responsive_oscilloscope" => vpre.replace(
            "pow ( balance * amplitude ,",
            "pow ( abs(balance * amplitude) ,",
        ),
        _ => vpre,
    };
    let fpre = match name {
        "workshop/2799421411/effects/audio_responsive_oscilloscope" => fpre.replace(
            "( v_TexCoord - 0.5 ) * vec2 ( ratio",
            "( v_TexCoord.xy - 0.5 ) * vec2 ( ratio",
        ),
        "effects/depthparallax" if fpre.contains("float numLayers = 24 ;") => fpre.replace(
            "for ( float i = 0.0 ; currentLayerDepth",
            "[unroll(24)] for ( float i = 0.0 ; currentLayerDepth",
        ),
        "effects/lightshafts" => {
            fpre.replace("pow ( fx , g_Exponent", "pow ( abs(fx) , g_Exponent")
        }
        "effects/pulse" => fpre.replace("pow ( pulse , g_Power", "pow ( abs(pulse) , g_Power"),
        "effects/shimmer" => fpre
            .replace("rotateVec2 ( v_TexCoord ,", "rotateVec2 ( v_TexCoord.xy ,")
            .replace(
                "vec3 shimmerColor = texSample2D ( g_Texture3 , frac ( shimmerCoord ) ) ;",
                "vec3 shimmerColor = texSample2D ( g_Texture3 , frac ( shimmerCoord ) ).rgb ;",
            ),
        "workshop/2545066564/effects/water_caustics"
            if vpre.contains("varying vec4 v_TexCoord") && fpre.contains("v_TexCoord . zw") =>
        {
            fpre.replace("varying vec2 v_TexCoord", "varying vec4 v_TexCoord")
                .replace("pow ( c , 1.4 )", "pow ( abs(c) , 1.4 )")
                .replace(
                    "texSample2D ( g_Texture0 , v_TexCoord )",
                    "texSample2D ( g_Texture0 , v_TexCoord.xy )",
                )
        }
        _ => fpre,
    };
    // Shared varying slot assignment (by name) so VS outputs link to PS inputs.
    let slots = varying_slots(&[&vpre, &fpre]);
    let vt = translate(&vpre, Stage::Vertex, &slots);
    let ft = translate(&fpre, Stage::Pixel, &slots);
    let vcode = compile_hlsl(&vt.hlsl, &format!("{name}.vert"), "lw_vs_main", "vs_5_0")?;
    let fcode = compile_hlsl(&ft.hlsl, &format!("{name}.frag"), "lw_ps_main", "ps_5_0")?;
    let mut vs = None;
    let mut ps = None;
    unsafe {
        gfx.device
            .CreateVertexShader(&vcode, None, Some(&mut vs))
            .map_err(werr("CreateVertexShader"))?;
        gfx.device
            .CreatePixelShader(&fcode, None, Some(&mut ps))
            .map_err(werr("CreatePixelShader"))?;
    }
    let mut samplers = vt.samplers.clone();
    samplers.extend(ft.samplers.clone());
    Ok(Program {
        name: name.to_string(),
        vs: vs.unwrap(),
        ps: ps.unwrap(),
        vs_cb: reflect_globals(gfx, &vcode)?,
        ps_cb: reflect_globals(gfx, &fcode)?,
        uniforms: src.uniforms.clone(),
        samplers,
        combos: combos.clone(),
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

impl Program {
    /// Upload uniforms to both stages' `$Globals` buffers and bind the program.
    pub fn bind(&self, gfx: &Gfx, u: &Uniforms) {
        for (cb, is_vs) in [(&self.vs_cb, true), (&self.ps_cb, false)] {
            let Some(buf) = &cb.buffer else { continue };
            let mut data = vec![0u8; cb.size.next_multiple_of(16) as usize];
            for (name, var) in &cb.vars {
                let Some(vals) = u.get(name) else { continue };
                let elems = var.elements.max(1) as usize;
                let comps = (var.rows * var.cols) as usize;
                if var.rows > 1 {
                    // Matrix (row-major packing): each row is a 16-byte register.
                    for r in 0..var.rows as usize {
                        for c in 0..var.cols as usize {
                            let src = r * var.cols as usize + c;
                            if let Some(f) = vals.get(src) {
                                let off = var.offset as usize + r * 16 + c * 4;
                                if off + 4 <= data.len() {
                                    data[off..off + 4].copy_from_slice(&f.to_le_bytes());
                                }
                            }
                        }
                    }
                } else if elems > 1 {
                    for e in 0..elems {
                        for c in 0..comps {
                            if let Some(f) = vals.get(e * comps + c) {
                                let off = var.offset as usize + e * 16 + c * 4;
                                if off + 4 <= data.len() {
                                    data[off..off + 4].copy_from_slice(&f.to_le_bytes());
                                }
                            }
                        }
                    }
                } else {
                    for c in 0..comps.min(vals.len().max(1)) {
                        // Broadcast scalars into vectors (e.g. "1" for a vec3 colour).
                        let f = if vals.len() == 1 {
                            vals[0]
                        } else {
                            vals.get(c).copied().unwrap_or(0.0)
                        };
                        let off = var.offset as usize + c * 4;
                        if off + 4 <= data.len() {
                            data[off..off + 4].copy_from_slice(&f.to_le_bytes());
                        }
                    }
                    if vals.len() == 1 && comps > 1 {
                        for c in 1..comps {
                            let off = var.offset as usize + c * 4;
                            if off + 4 <= data.len() {
                                data[off..off + 4].copy_from_slice(&vals[0].to_le_bytes());
                            }
                        }
                    }
                }
            }
            unsafe {
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                if gfx
                    .ctx
                    .Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))
                    .is_ok()
                {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), m.pData as *mut u8, data.len());
                    gfx.ctx.Unmap(buf, 0);
                }
                if is_vs {
                    gfx.ctx.VSSetConstantBuffers(0, Some(&[Some(buf.clone())]));
                } else {
                    gfx.ctx.PSSetConstantBuffers(0, Some(&[Some(buf.clone())]));
                }
            }
        }
        unsafe {
            gfx.ctx.VSSetShader(&self.vs, None);
            gfx.ctx.PSSetShader(&self.ps, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_constructors() {
        assert_eq!(
            fix_scalar_constructors("vec3 a = vec3(1.0);"),
            "vec3 a = ((float3)(1.0));"
        );
        assert_eq!(fix_scalar_constructors("vec3(1, 2, 3)"), "vec3(1, 2, 3)");
        assert_eq!(
            fix_scalar_constructors("vec2(f(a, b))"),
            "((float2)(f(a, b)))"
        );
        assert_eq!(fix_scalar_constructors("myvec2(x)"), "myvec2(x)");
        assert_eq!(
            fix_scalar_constructors("vec4(vec3(x), 1)"),
            "vec4(((float3)(x)), 1)"
        );
    }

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

    #[test]
    fn compile_reports_all_diagnostics() {
        let error = compile_hlsl(
            "float4 main() : SV_Target { float x = float2(1,2); return missing_variable; }",
            "diagnostics",
            "main",
            "ps_5_0",
        )
        .unwrap_err();
        assert!(
            error.contains("warning") && error.contains("missing_variable"),
            "{error}"
        );
    }

    #[test]
    fn authored_scalar_mod_can_coexist_with_vector_mod() {
        let source = "float mod(float a, float b) { return a - b * floor(a / b); }\n\
                      void main() { gl_FragColor = mod(vec4(2.0), 3.0) * mod(5.0, 3.0); }";
        let ft = translate(source, Stage::Pixel, &varying_slots(&[source]));
        compile_hlsl(&ft.hlsl, "scalar-mod", "lw_ps_main", "ps_5_0").unwrap();
    }

    #[test]
    fn translate_and_compile_minimal_pair() {
        let vert = "uniform mat4 g_ModelViewProjectionMatrix;\nattribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nvarying vec2 v_TexCoord;\n\
                    void main() { gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix); v_TexCoord = a_TexCoord; }\n";
        let frag = "uniform sampler2D g_Texture0;\nuniform float g_Time;\nuniform vec3 g_Tint;\nvarying vec2 v_TexCoord;\nconst float K = 2.0;\n\
                    void main() { vec4 c = texSample2D(g_Texture0, v_TexCoord + vec2(mod(g_Time, 1.0), 0)); gl_FragColor = c * vec4(g_Tint, 1) * K + vec4(0.0); }\n";
        let src = ShaderSource {
            vert: vert.into(),
            frag: frag.into(),
            combos: vec![],
            uniforms: vec![],
        };
        let defs = BTreeMap::new();
        let vpre = preprocess(&src.vert, "t.vert", &defs).unwrap();
        let fpre = preprocess(&src.frag, "t.frag", &defs).unwrap();
        let slots = varying_slots(&[&vpre, &fpre]);
        let vt = translate(&vpre, Stage::Vertex, &slots);
        let ft = translate(&fpre, Stage::Pixel, &slots);
        assert_eq!(ft.samplers.get("g_Texture0"), Some(&0));
        compile_hlsl(&vt.hlsl, "t.vert", "lw_vs_main", "vs_5_0")
            .unwrap_or_else(|e| panic!("{e}\n{}", vt.hlsl));
        compile_hlsl(&ft.hlsl, "t.frag", "lw_ps_main", "ps_5_0")
            .unwrap_or_else(|e| panic!("{e}\n{}", ft.hlsl));
    }

    /// Regression: a varying declared only in the VS must not shift the PS input registers.
    #[test]
    fn vs_only_varyings_keep_ps_layout_aligned() {
        let vert = "attribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nvarying vec3 v_TexCoord;\nvarying vec2 v_Ratio;\nvarying vec2 v_Base;\nvarying vec2 v_CutUV;\n\
                    void main() { gl_Position = vec4(a_Position, 1.0); v_TexCoord = vec3(a_TexCoord, 0.0); v_Ratio = vec2(9.0, 9.0); v_CutUV = a_TexCoord; }\n";
        let frag = "varying vec3 v_TexCoord;\nvarying vec2 v_CutUV;\nvoid main() { gl_FragColor = vec4(v_CutUV, v_TexCoord.x, 1.0); }\n";
        let defs = BTreeMap::new();
        let vpre = preprocess(vert, "t.vert", &defs).unwrap();
        let fpre = preprocess(frag, "t.frag", &defs).unwrap();
        let slots = varying_slots(&[&vpre, &fpre]);
        let vt = translate(&vpre, Stage::Vertex, &slots);
        let ft = translate(&fpre, Stage::Pixel, &slots);
        let members = |h: &str, s: &str| -> Vec<String> {
            let st = &h[h.find(s).unwrap()..];
            let st = &st[..st.find("};").unwrap()];
            st.lines()
                .filter_map(|l| l.split(':').nth(1))
                .map(|x| x.trim().trim_end_matches(';').to_string())
                .collect()
        };
        assert_eq!(
            members(&vt.hlsl, "struct LW_VSOut"),
            members(&ft.hlsl, "struct LW_PSIn")
        );
        compile_hlsl(&vt.hlsl, "t.vert", "lw_vs_main", "vs_5_0")
            .unwrap_or_else(|e| panic!("{e}\n{}", vt.hlsl));
        compile_hlsl(&ft.hlsl, "t.frag", "lw_ps_main", "ps_5_0")
            .unwrap_or_else(|e| panic!("{e}\n{}", ft.hlsl));
    }
}
