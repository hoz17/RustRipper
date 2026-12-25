//! Tests with small SPIR-V programs, which are written here instruction by instruction.

use ripper_io::UnityVersion;
use ripper_shader::blob::{Buffer, Field, Parameters, Program, Texture};
use ripper_shader::simplify::simplify;
use ripper_shader::{dxbc, eval, glsl, hlsl, smolv, spirv, vulkan};

/// Puts instructions together: the number of the instruction and its words
fn module(instructions: &[(u32, &[u32])]) -> Vec<u8> {
    let mut words = vec![spirv::MAGIC, 0x10000, 0, 100, 0];
    for (code, operands) in instructions {
        words.push((operands.len() as u32 + 1) << 16 | code);
        words.extend_from_slice(operands);
    }
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// The programs of a pass, as Unity stores them: a table with the places of the parts
fn program(vertex: &[u8], fragment: &[u8]) -> Program {
    let mut data = Vec::new();
    let start = 4 + 5 * 8;
    for number in [0, start, vertex.len(), start + vertex.len(), fragment.len(), 0, 0, 0, 0, 0, 0] {
        data.extend((number as u32).to_le_bytes());
    }
    data.extend(vertex);
    data.extend(fragment);
    // The position is the first input.
    Program { kind: 25, keywords: Vec::new(), data, channels: vec![(0, 13)] }
}

/// float4 types and a program which writes `matrix * position`, with the position turned around as for Vulkan
fn vertex() -> Vec<u8> {
    let mut code: Vec<(u32, Vec<u32>)> = vec![
        (15, vec![0, 1, 0x6E69616D, 0, 20, 21]),
        // The input is at place 0, and the output is the position.
        (71, vec![20, 30, 0]),
        (71, vec![21, 11, 0]),
        (72, vec![11, 0, 35, 0]),
        (71, vec![11, 2]),
        (71, vec![22, 34, 1]),
        (71, vec![22, 33, 0]),
        (19, vec![2]),
        (33, vec![3, 2]),
        (22, vec![4, 32]),
        (23, vec![5, 4, 4]),
        (21, vec![6, 32, 1]),
        (43, vec![6, 7, 4]),
        (43, vec![6, 30, 0]),
        (43, vec![6, 31, 1]),
        (43, vec![6, 32, 2]),
        (43, vec![6, 33, 3]),
        (28, vec![10, 5, 7]),
        (30, vec![11, 10]),
        (32, vec![12, 2, 11]),
        (32, vec![13, 1, 5]),
        (32, vec![14, 3, 5]),
        (32, vec![15, 2, 5]),
        (32, vec![16, 3, 4]),
        (59, vec![13, 20, 1]),
        (59, vec![14, 21, 3]),
        (59, vec![12, 22, 2]),
        (54, vec![2, 1, 0, 3]),
        (248, vec![8]),
        (61, vec![5, 40, 20]),
    ];
    for column in 0..4 {
        let id = 50 + column * 5;
        code.push((79, vec![5, id, 40, 40, column, column, column, column]));
        code.push((65, vec![15, id + 1, 22, 30, 30 + column]));
        code.push((61, vec![5, id + 2, id + 1]));
        code.push((133, vec![5, id + 3, id, id + 2]));
        if column > 0 {
            let before = if column == 1 { 53 } else { id - 1 };
            code.push((129, vec![5, id + 4, before, id + 3]));
        }
    }
    code.push((62, vec![21, 69]));
    code.push((65, vec![16, 80, 21, 31]));
    code.push((61, vec![4, 81, 80]));
    code.push((127, vec![4, 82, 81]));
    code.push((62, vec![80, 82]));
    code.push((253, vec![]));
    code.push((56, vec![]));
    let borrowed: Vec<(u32, &[u32])> = code.iter().map(|(c, w)| (*c, &w[..])).collect();
    module(&borrowed)
}

/// `color = texture.x > 0.5 ? texture : 0`, with a condition instead of a selection
fn fragment() -> Vec<u8> {
    module(&[
        (15, &[4, 1, 0x6E69616D, 0, 20, 21]),
        (71, &[20, 30, 0]),
        (71, &[21, 30, 0]),
        (71, &[22, 34, 0]),
        (71, &[22, 33, 0]),
        (71, &[23, 34, 0]),
        (71, &[23, 33, 1]),
        (19, &[2]),
        (33, &[3, 2]),
        (22, &[4, 32]),
        (23, &[5, 4, 4]),
        (23, &[6, 4, 2]),
        (20, &[7]),
        (25, &[8, 4, 1, 0, 0, 0, 1, 0]),
        (26, &[9]),
        (27, &[10, 8]),
        (43, &[4, 30, 0x3F00_0000]),
        (43, &[4, 31, 0]),
        (44, &[5, 32, 31, 31, 31, 31]),
        (32, &[11, 1, 6]),
        (32, &[12, 3, 5]),
        (32, &[13, 0, 8]),
        (32, &[14, 0, 9]),
        (32, &[15, 7, 5]),
        (59, &[11, 20, 1]),
        (59, &[12, 21, 3]),
        (59, &[13, 22, 0]),
        (59, &[14, 23, 0]),
        (54, &[2, 1, 0, 3]),
        (248, &[40]),
        (59, &[15, 41, 7]),
        (61, &[8, 42, 22]),
        (61, &[9, 43, 23]),
        (86, &[10, 44, 42, 43]),
        (61, &[6, 45, 20]),
        (87, &[5, 46, 44, 45]),
        (81, &[4, 47, 46, 0]),
        (186, &[7, 48, 47, 30]),
        (247, &[52, 0]),
        (250, &[48, 50, 51]),
        (248, &[50]),
        (62, &[41, 46]),
        (249, &[52]),
        (248, &[51]),
        (62, &[41, 32]),
        (249, &[52]),
        (248, &[52]),
        (61, &[5, 53, 41]),
        (62, &[21, 53]),
        (253, &[]),
        (56, &[]),
    ])
}

fn parameters() -> Parameters {
    let matrix = Field { name: "_Matrix".to_owned(), rows: 4, columns: 4, is_matrix: true, ..Default::default() };
    Parameters {
        buffers: vec![Buffer { name: "Values".to_owned(), size: 64, fields: vec![matrix] }],
        buffer_slots: vec![("Values".to_owned(), 1 << 16)],
        textures: vec![Texture { name: "_MainTex".to_owned(), slot: 0, sampler: 1, dimension: 2, is_multisampled: false }],
        ..Default::default()
    }
}

#[test]
fn programs_become_readable() {
    let program = program(&vertex(), &fragment());
    let (mut vertex, mut fragment) = vulkan::read(&program, &parameters(), UnityVersion::new(2022, 3, 0)).unwrap();
    for function in [&mut vertex, &mut fragment] {
        let before = function.clone();
        simplify(function);
        for seed in 0..20 {
            let (a, b) = (eval::run(&before, seed).unwrap(), eval::run(function, seed).unwrap());
            assert!(eval::is_same(&a, &b), "{a:?} became {b:?}");
        }
    }
    let text = hlsl::write_pass(&vertex, &mut fragment);
    assert!(text.contains("\to.position = mul(_Matrix, v.vertex);\n"), "{text}");
    assert!(text.contains("cbuffer Values\n{\n\tfloat4x4 _Matrix;\n};\n"), "{text}");
    assert!(text.contains("\tfloat4 mainTexColor = _MainTex.Sample(sampler_MainTex, i.texcoord0);\n"), "{text}");
    assert!(text.contains("\treturn mainTexColor.x > 0.5 ? mainTexColor : 0.0;\n"), "{text}");
}

#[test]
fn damaged_programs_are_errors() {
    let good = program(&vertex(), &fragment());
    for length in (0..good.data.len()).step_by(7) {
        let damaged = Program { data: good.data[..length].to_vec(), kind: 25, channels: Vec::new(), keywords: Vec::new() };
        let _ = vulkan::read(&damaged, &parameters(), UnityVersion::new(2022, 3, 0));
    }
    assert!(smolv::decode(b"LOMS").is_err());
    assert!(smolv::decode(&[0x4C, 0x4F, 0x4D, 0x53, 0, 0, 1, 0, 0, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0, 0, 0, 0xFF, 0xFF]).is_err());
}

#[test]
fn numbers_are_written_as_hlsl() {
    assert_eq!(hlsl::float_text(1.0), "1.0");
    assert_eq!(hlsl::float_text(0.1), "0.1");
    assert_eq!(hlsl::float_text(-2.5), "-2.5");
    assert_eq!(hlsl::float_text(1e-9), "1e-9");
    assert_eq!(hlsl::float_text(f32::INFINITY), "asfloat(0x7F800000)");
}

/// A container of Direct3D with descriptions of the inputs and outputs, and the code after the version and the length
fn container(is_vertex: bool, inputs: &[(&str, u32, u32, u32)], outputs: &[(&str, u32, u32, u32)], code: &[u32]) -> Program {
    let signature = |elements: &[(&str, u32, u32, u32)]| {
        let mut names = Vec::new();
        let mut words = vec![elements.len() as u32, 8];
        for &(name, index, register, mask) in elements {
            words.extend([(8 + elements.len() * 24 + names.len()) as u32, index, 0, 3, register, mask]);
            names.extend(name.bytes().chain([0]));
        }
        let mut data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        data.extend(names);
        data
    };
    let mut all = vec![u32::from(is_vertex) << 16 | 0x50, code.len() as u32 + 2];
    all.extend(code);
    let code: Vec<u8> = all.iter().flat_map(|w| w.to_le_bytes()).collect();
    let chunks = [(b"ISGN", signature(inputs)), (b"OSGN", signature(outputs)), (b"SHEX", code)];
    let mut data = b"DXBC".to_vec();
    data.extend([0; 24]);
    data.extend((chunks.len() as u32).to_le_bytes());
    let mut at = 32 + chunks.len() * 4;
    for (_, content) in &chunks {
        data.extend((at as u32).to_le_bytes());
        at += 8 + content.len();
    }
    for (name, content) in &chunks {
        data.extend(*name);
        data.extend((content.len() as u32).to_le_bytes());
        data.extend(content);
    }
    // Unity writes 38 bytes before it.
    data.splice(0..0, [2; 38]);
    Program { kind: 17, keywords: Vec::new(), data, channels: Vec::new() }
}

/// The first word of an instruction
fn code(number: u32, length: u32) -> u32 {
    length << 24 | number
}

/// Operands with one index: a mask of the written components, or the components which are read
fn target(kind: u32, mask: u32) -> u32 {
    2 | mask << 4 | kind << 12 | 1 << 20
}

fn source(kind: u32, components: [u32; 4]) -> u32 {
    2 | 1 << 2 | components.iter().enumerate().map(|(i, c)| c << (4 + i * 2)).sum::<u32>() | kind << 12 | 1 << 20
}

const XYZW: [u32; 4] = [0, 1, 2, 3];

fn direct3d_vertex() -> Program {
    let constant = source(8, XYZW) + (1 << 20);
    container(
        true,
        &[("POSITION", 0, 0, 15)],
        &[("SV_POSITION", 0, 0, 15)],
        &[
            // dcl_constantbuffer cb0[4], dcl_temps 1
            code(89, 4),
            constant,
            0,
            4,
            code(104, 2),
            1,
            // r0 = v0.y * cb0[1]; r0 = cb0[0] * v0.x + r0; r0 = cb0[2] * v0.z + r0; o0 = cb0[3] * v0.w + r0
            code(56, 8),
            target(0, 15),
            0,
            source(1, [1; 4]),
            0,
            constant,
            0,
            1,
            code(50, 10),
            target(0, 15),
            0,
            constant,
            0,
            0,
            source(1, [0; 4]),
            0,
            source(0, XYZW),
            0,
            code(50, 10),
            target(0, 15),
            0,
            constant,
            0,
            2,
            source(1, [2; 4]),
            0,
            source(0, XYZW),
            0,
            code(50, 10),
            target(2, 15),
            0,
            constant,
            0,
            3,
            source(1, [3; 4]),
            0,
            source(0, XYZW),
            0,
            code(62, 1),
        ],
    )
}

/// Discards pixels which are too dark, and uses a bit pattern as the number 1.
fn direct3d_fragment() -> Program {
    let number = 1 | 4 << 12;
    container(
        false,
        &[("SV_POSITION", 0, 0, 15), ("TEXCOORD", 0, 1, 3)],
        &[("SV_TARGET", 0, 0, 15)],
        &[
            // dcl_sampler s0, dcl_resource_texture2d t0, dcl_input_ps linear v1.xy, dcl_temps 2
            code(90, 3),
            6 << 12 | 1 << 20,
            0,
            code(88, 4) | 3 << 11,
            7 << 12 | 1 << 20,
            0,
            0x5555,
            code(98, 3) | 2 << 11,
            target(1, 3),
            1,
            code(104, 2),
            2,
            // r0 = sample(v1.xy, t0, s0)
            code(69, 9),
            target(0, 15),
            0,
            source(1, [0, 1, 0, 0]),
            1,
            source(7, XYZW),
            0,
            6 << 12 | 1 << 20,
            0,
            // r1.x = r0.x < 0.5; discard_nz r1.x; r1.x = r1.x & 1.0
            code(49, 7),
            target(0, 1),
            1,
            source(0, [0; 4]),
            0,
            number,
            0x3F00_0000,
            code(13, 3) | 1 << 18,
            source(0, [0; 4]),
            1,
            // r1.y = r0.y >= 0.25; r1.y = r1.y & 1.0; o0 = r0 * r1.y
            code(29, 7),
            target(0, 2),
            1,
            source(0, [1; 4]),
            0,
            number,
            0x3E80_0000,
            code(1, 7),
            target(0, 2),
            1,
            source(0, [1; 4]),
            1,
            number,
            0x3F80_0000,
            code(56, 7),
            target(2, 15),
            0,
            source(0, XYZW),
            0,
            source(0, [1; 4]),
            1,
            code(62, 1),
        ],
    )
}

#[test]
fn direct3d_programs_become_readable() {
    let parameters = Parameters {
        buffer_slots: vec![("Values".to_owned(), 0)],
        textures: vec![Texture { name: "_MainTex".to_owned(), slot: 0, sampler: 0, dimension: 2, is_multisampled: false }],
        ..parameters()
    };
    let (first, second) = (direct3d_vertex(), direct3d_fragment());
    let (mut vertex, mut fragment) = dxbc::read((&first, &parameters), (&second, &parameters)).unwrap();
    for function in [&mut vertex, &mut fragment] {
        let before = function.clone();
        simplify(function);
        for seed in 0..20 {
            let (a, b) = (eval::run(&before, seed).unwrap(), eval::run(function, seed).unwrap());
            assert!(eval::is_same(&a, &b), "{a:?} became {b:?}");
        }
    }
    let text = hlsl::write_pass(&vertex, &mut fragment);
    assert!(text.contains("\to.position = mul(_Matrix, v.vertex);\n"), "{text}");
    assert!(text.contains("\tfloat4 mainTexColor = _MainTex.Sample(sampler_MainTex, i.texcoord0);\n"), "{text}");
    assert!(text.contains("\tif (mainTexColor.x < 0.5)\n\t{\n\t\tdiscard;\n\t}\n"), "{text}");
    assert!(text.contains("\treturn mainTexColor * (mainTexColor.y >= 0.25 ? 1.0 : 0.0);\n"), "{text}");
    // Programs which are cut off are errors.
    for length in 0..first.data.len() {
        let damaged = Program { data: first.data[..length].to_vec(), kind: 17, channels: Vec::new(), keywords: Vec::new() };
        assert!(dxbc::read((&damaged, &parameters), (&second, &parameters)).is_err());
    }
}

const OPENGL: &str = "#ifdef VERTEX
#version 300 es
#define UNITY_LOCATION(x) layout(location = x)
#define UNITY_UNIFORM
uniform vec4 hlslcc_mtx4x4unity_MatrixVP[4];
layout(std140) uniform UnityPerMaterial {
    UNITY_UNIFORM vec4 _MainTex_ST;
    UNITY_UNIFORM vec4 Xhlslcc_UnusedX_Color;
    UNITY_UNIFORM int _Count;
};
in highp vec4 in_POSITION0;
in highp vec2 in_TEXCOORD0;
out highp vec2 vs_TEXCOORD0;
vec4 u_xlat0;
int int_bitfieldInsert(int base, int insert, int offset, int bits) {
    uint mask = uint(~(int(~0) << uint(bits)) << uint(offset));
    return int((uint(base) & ~mask) | ((uint(insert) << uint(offset)) & mask));
}
float early(float a) { if (a < 0.0) return -a; a += 1.0; return a; }
void main()
{
    u_xlat0 = in_POSITION0.yyyy * hlslcc_mtx4x4unity_MatrixVP[1];
    u_xlat0 = hlslcc_mtx4x4unity_MatrixVP[0] * in_POSITION0.xxxx + u_xlat0;
    u_xlat0 = hlslcc_mtx4x4unity_MatrixVP[2] * in_POSITION0.zzzz + u_xlat0;
    gl_Position = u_xlat0 + hlslcc_mtx4x4unity_MatrixVP[3];
    vs_TEXCOORD0.xy = in_TEXCOORD0.xy * _MainTex_ST.xy + _MainTex_ST.zw;
    for(int i = 0 ; i<_Count ; i++) { if (i == 2) { continue; } vs_TEXCOORD0.x += early(float(int_bitfieldInsert(1, i, 1, 3))); }
    return;
}
#endif
#ifdef FRAGMENT
#version 300 es
precision highp float;
#define UNITY_LOCATION(x) layout(location = x)
vec4 hlslcc_FragCoord = vec4(gl_FragCoord.xyz, 1.0/gl_FragCoord.w);
UNITY_LOCATION(0) uniform mediump sampler2D _MainTex;
UNITY_LOCATION(1) uniform mediump sampler2DShadow hlslcc_zcmp_ShadowMap;
in highp vec2 vs_TEXCOORD0;
layout(location = 0) out mediump vec4 SV_Target0;
vec4 u_xlat0;
bvec2 u_xlatb0;
void main()
{
    u_xlat0 = texture(_MainTex, vs_TEXCOORD0.xy);
    u_xlatb0.xy = lessThan(u_xlat0.xyxx, vec4(0.5, 0.25, 0.0, 0.0)).xy;
    if(((int(u_xlatb0.x) * int(0xffffffffu)))!=0){discard;}
    vec3 txVec0 = vec3(hlslcc_FragCoord.xy,hlslcc_FragCoord.w);
    u_xlat0.x = textureLod(hlslcc_zcmp_ShadowMap, txVec0, 0.0) * float(textureSize(_MainTex, 0).x);
    SV_Target0 = u_xlatb0.y ? u_xlat0.xxxw : vec4(inversesqrt(u_xlat0.x));
    return;
}
#endif
";

#[test]
fn opengl_programs_become_readable() {
    let (mut vertex, mut fragment) = glsl::read(OPENGL.as_bytes()).unwrap();
    for function in [&mut vertex, &mut fragment] {
        let before = function.clone();
        simplify(function);
        for seed in 0..20 {
            let (a, b) = (eval::run(&before, seed).unwrap(), eval::run(function, seed).unwrap());
            assert!(eval::is_same(&a, &b), "{a:?} became {b:?}");
        }
    }
    let text = hlsl::write_pass(&vertex, &mut fragment);
    for part in [
        "cbuffer UnityPerMaterial\n{\n\tfloat4 _MainTex_ST;\n\tint _Count;\n};",
        "\to.position = mul(unity_MatrixVP, float4(v.vertex.xyz, 1.0));\n",
        "SamplerComparisonState sampler_ShadowMap;",
        "_ShadowMap.SampleCmpLevelZero(sampler_ShadowMap, i.position.xy, i.position.w)",
        "\t\tdiscard;\n",
        "tex.GetDimensions(level, size.x, size.y, size.w);",
        "textureSize(_MainTex, 0u)",
    ] {
        assert!(text.contains(part), "{part} is missing in {text}");
    }
    // Texts which are cut off are errors, or programs without the rest.
    for length in 0..OPENGL.len() {
        let _ = glsl::read(&OPENGL.as_bytes()[..length]);
    }
}

/// A program for Metal as Unity stores it: a few numbers, the name of the function and the text
fn metal(text: &str) -> Vec<u8> {
    let mut data = Vec::new();
    for number in [0xf00d_cafe_u32, 16, 0, 0] {
        data.extend(number.to_le_bytes());
    }
    data.extend(b"xlatMtlMain\0#include <metal_stdlib>\nusing namespace metal;\n");
    data.extend(text.as_bytes());
    data
}

#[test]
fn metal_programs_become_readable() {
    let vertex = metal(
        "struct VGlobals_Type { float4 hlslcc_mtx4x4unity_MatrixVP[4]; float4 _MainTex_ST; };
        struct Mtl_VertexIn { float4 POSITION0 [[ attribute(0) ]] ; float2 TEXCOORD0 [[ attribute(1) ]] ; };
        struct Mtl_VertexOut { float4 mtl_Position [[ position, invariant ]]; float2 TEXCOORD0 [[ user(TEXCOORD0) ]]; };
        vertex Mtl_VertexOut xlatMtlMain(
            constant VGlobals_Type& VGlobals [[ buffer(0) ]],
            Mtl_VertexIn input [[ stage_in ]])
        {
            Mtl_VertexOut output;
            float4 u_xlat0;
            u_xlat0 = input.POSITION0.yyyy * VGlobals.hlslcc_mtx4x4unity_MatrixVP[1];
            u_xlat0 = fma(VGlobals.hlslcc_mtx4x4unity_MatrixVP[0], input.POSITION0.xxxx, u_xlat0);
            u_xlat0 = fma(VGlobals.hlslcc_mtx4x4unity_MatrixVP[2], input.POSITION0.zzzz, u_xlat0);
            output.mtl_Position = fma(VGlobals.hlslcc_mtx4x4unity_MatrixVP[3], input.POSITION0.wwww, u_xlat0);
            output.TEXCOORD0.xy = fma(input.TEXCOORD0.xy, VGlobals._MainTex_ST.xy, VGlobals._MainTex_ST.zw);
            return output;
        }",
    );
    let fragment = metal(
        "constant uint32_t rp_output_remap_mask [[ function_constant(1) ]];
        constant const uint rp_output_remap_0 = (rp_output_remap_mask >> 0) & 0xF;
        constexpr sampler sampler_LinearClamp(filter::linear,mip_filter::nearest,address::clamp_to_edge);
        struct Mtl_FragmentIn { float2 TEXCOORD0 [[ user(TEXCOORD0) ]] ; };
        struct Mtl_FragmentOut { half4 SV_Target0 [[ color(rp_output_remap_0) ]]; };
        fragment Mtl_FragmentOut xlatMtlMain(
            texture2d<half, access::sample > _MainTex [[ texture(0) ]] ,
            texture2d_array<float, access::sample > _Slices [[ texture(1) ]] ,
            bool mtl_FrontFace [[ front_facing ]],
            Mtl_FragmentIn input [[ stage_in ]])
        {
            Mtl_FragmentOut output;
            half4 u_xlat16_0;
            bool u_xlatb1;
            u_xlat16_0 = _MainTex.sample(sampler_LinearClamp, input.TEXCOORD0.xy, bias(-1.0));
            u_xlatb1 = u_xlat16_0.w<half(0.5h);
            if(u_xlatb1){discard_fragment();}
            u_xlat16_0 = u_xlat16_0 * half4(_Slices.sample(sampler_LinearClamp, input.TEXCOORD0.xy, round(input.TEXCOORD0.x)));
            output.SV_Target0.xyz = select(u_xlat16_0.xyz, u_xlat16_0.zyx, bool3(mtl_FrontFace));
            output.SV_Target0.w = half(as_type<float>(0x3f000000u));
            return output;
        }",
    );
    let (mut vertex, mut fragment) = glsl::read_metal(&vertex, &fragment).unwrap();
    let before = [vertex.clone(), fragment.clone()];
    simplify(&mut vertex);
    simplify(&mut fragment);
    for (before, after) in before.iter().zip([&vertex, &fragment]) {
        for seed in 1..9 {
            assert!(eval::is_same(&eval::run(before, seed).unwrap(), &eval::run(after, seed).unwrap()));
        }
    }
    let text = hlsl::write_pass(&vertex, &mut fragment);
    for part in [
        "o.position = mul(unity_MatrixVP, v.vertex);",
        "o.texcoord0 = v.texcoord0 * _MainTex_ST.xy + _MainTex_ST.zw;",
        "SamplerState sampler_LinearClamp;",
        "Texture2DArray _Slices;",
        "_MainTex.SampleBias(sampler_LinearClamp, i.texcoord0, -1.0)",
        // The number of the texture in an array is rounded by HLSL.
        "_Slices.Sample(sampler_LinearClamp, i.texcoord0.xyx)",
        "discard;",
        "bool isFrontFace : SV_IsFrontFace",
        "0.5",
    ] {
        assert!(text.contains(part), "{part} is missing in\n{text}");
    }
}

#[test]
fn compiled_metal_programs_are_errors() {
    let mut data = metal("");
    let start = data.iter().position(|b| *b == b'#').unwrap();
    data.truncate(start);
    data.extend(b"MTLB\x01\x00");
    let error = glsl::read_metal(&data, &data).unwrap_err().to_string();
    assert!(error.contains("compiled form"), "{error}");
}
