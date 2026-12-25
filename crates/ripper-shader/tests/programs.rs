//! Tests with small SPIR-V programs, which are written here instruction by instruction.

use ripper_io::UnityVersion;
use ripper_shader::blob::{Buffer, Field, Parameters, Program, Texture};
use ripper_shader::simplify::simplify;
use ripper_shader::{eval, hlsl, smolv, spirv, vulkan};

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
