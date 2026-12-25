//! Reads the instructions of a SPIR-V module.

use ripper_io::{Error, Result};

pub const MAGIC: u32 = 0x0723_0203;

/// The numbers of the instructions which are used here
#[rustfmt::skip]
pub mod op {
    pub const UNDEF: u32 = 1;
    pub const EXT_INST: u32 = 12;
    pub const ENTRY_POINT: u32 = 15;
    pub const EXECUTION_MODE: u32 = 16;
    pub const TYPE_VOID: u32 = 19;
    pub const TYPE_BOOL: u32 = 20;
    pub const TYPE_INT: u32 = 21;
    pub const TYPE_FLOAT: u32 = 22;
    pub const TYPE_VECTOR: u32 = 23;
    pub const TYPE_MATRIX: u32 = 24;
    pub const TYPE_IMAGE: u32 = 25;
    pub const TYPE_SAMPLER: u32 = 26;
    pub const TYPE_SAMPLED_IMAGE: u32 = 27;
    pub const TYPE_ARRAY: u32 = 28;
    pub const TYPE_RUNTIME_ARRAY: u32 = 29;
    pub const TYPE_STRUCT: u32 = 30;
    pub const TYPE_POINTER: u32 = 32;
    pub const CONSTANT_TRUE: u32 = 41;
    pub const CONSTANT_FALSE: u32 = 42;
    pub const CONSTANT: u32 = 43;
    pub const CONSTANT_COMPOSITE: u32 = 44;
    pub const CONSTANT_NULL: u32 = 46;
    pub const SPEC_CONSTANT_TRUE: u32 = 48;
    pub const SPEC_CONSTANT_FALSE: u32 = 49;
    pub const SPEC_CONSTANT: u32 = 50;
    pub const SPEC_CONSTANT_COMPOSITE: u32 = 51;
    pub const FUNCTION: u32 = 54;
    pub const FUNCTION_PARAMETER: u32 = 55;
    pub const FUNCTION_END: u32 = 56;
    pub const FUNCTION_CALL: u32 = 57;
    pub const VARIABLE: u32 = 59;
    pub const LOAD: u32 = 61;
    pub const STORE: u32 = 62;
    pub const ACCESS_CHAIN: u32 = 65;
    pub const IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
    pub const DECORATE: u32 = 71;
    pub const MEMBER_DECORATE: u32 = 72;
    pub const VECTOR_EXTRACT_DYNAMIC: u32 = 77;
    pub const VECTOR_SHUFFLE: u32 = 79;
    pub const COMPOSITE_CONSTRUCT: u32 = 80;
    pub const COMPOSITE_EXTRACT: u32 = 81;
    pub const COMPOSITE_INSERT: u32 = 82;
    pub const COPY_OBJECT: u32 = 83;
    pub const SAMPLED_IMAGE: u32 = 86;
    pub const IMAGE_SAMPLE_IMPLICIT_LOD: u32 = 87;
    pub const IMAGE_SAMPLE_EXPLICIT_LOD: u32 = 88;
    pub const IMAGE_SAMPLE_DREF_IMPLICIT_LOD: u32 = 89;
    pub const IMAGE_SAMPLE_DREF_EXPLICIT_LOD: u32 = 90;
    pub const IMAGE_FETCH: u32 = 95;
    pub const IMAGE_GATHER: u32 = 96;
    pub const IMAGE_DREF_GATHER: u32 = 97;
    pub const IMAGE_READ: u32 = 98;
    pub const IMAGE_WRITE: u32 = 99;
    pub const IMAGE: u32 = 100;
    pub const IMAGE_QUERY_SIZE_LOD: u32 = 103;
    pub const IMAGE_QUERY_SIZE: u32 = 104;
    pub const IMAGE_QUERY_LEVELS: u32 = 106;
    pub const CONVERT_F_TO_U: u32 = 109;
    pub const CONVERT_F_TO_S: u32 = 110;
    pub const CONVERT_S_TO_F: u32 = 111;
    pub const CONVERT_U_TO_F: u32 = 112;
    pub const U_CONVERT: u32 = 113;
    pub const S_CONVERT: u32 = 114;
    pub const F_CONVERT: u32 = 115;
    pub const BITCAST: u32 = 124;
    pub const S_NEGATE: u32 = 126;
    pub const F_NEGATE: u32 = 127;
    pub const I_ADD: u32 = 128;
    pub const F_ADD: u32 = 129;
    pub const I_SUB: u32 = 130;
    pub const F_SUB: u32 = 131;
    pub const I_MUL: u32 = 132;
    pub const F_MUL: u32 = 133;
    pub const U_DIV: u32 = 134;
    pub const S_DIV: u32 = 135;
    pub const F_DIV: u32 = 136;
    pub const U_MOD: u32 = 137;
    pub const S_REM: u32 = 138;
    pub const S_MOD: u32 = 139;
    pub const F_REM: u32 = 140;
    pub const F_MOD: u32 = 141;
    pub const VECTOR_TIMES_SCALAR: u32 = 142;
    pub const VECTOR_TIMES_MATRIX: u32 = 144;
    pub const MATRIX_TIMES_VECTOR: u32 = 145;
    pub const DOT: u32 = 148;
    pub const ANY: u32 = 154;
    pub const ALL: u32 = 155;
    pub const IS_NAN: u32 = 156;
    pub const IS_INF: u32 = 157;
    pub const LOGICAL_EQUAL: u32 = 164;
    pub const LOGICAL_NOT_EQUAL: u32 = 165;
    pub const LOGICAL_OR: u32 = 166;
    pub const LOGICAL_AND: u32 = 167;
    pub const LOGICAL_NOT: u32 = 168;
    pub const SELECT: u32 = 169;
    pub const I_EQUAL: u32 = 170;
    pub const I_NOT_EQUAL: u32 = 171;
    pub const U_GREATER_THAN: u32 = 172;
    pub const S_GREATER_THAN: u32 = 173;
    pub const U_GREATER_THAN_EQUAL: u32 = 174;
    pub const S_GREATER_THAN_EQUAL: u32 = 175;
    pub const U_LESS_THAN: u32 = 176;
    pub const S_LESS_THAN: u32 = 177;
    pub const U_LESS_THAN_EQUAL: u32 = 178;
    pub const S_LESS_THAN_EQUAL: u32 = 179;
    pub const F_ORD_EQUAL: u32 = 180;
    pub const F_UNORD_EQUAL: u32 = 181;
    pub const F_ORD_NOT_EQUAL: u32 = 182;
    pub const F_UNORD_NOT_EQUAL: u32 = 183;
    pub const F_ORD_LESS_THAN: u32 = 184;
    pub const F_UNORD_LESS_THAN: u32 = 185;
    pub const F_ORD_GREATER_THAN: u32 = 186;
    pub const F_UNORD_GREATER_THAN: u32 = 187;
    pub const F_ORD_LESS_THAN_EQUAL: u32 = 188;
    pub const F_UNORD_LESS_THAN_EQUAL: u32 = 189;
    pub const F_ORD_GREATER_THAN_EQUAL: u32 = 190;
    pub const F_UNORD_GREATER_THAN_EQUAL: u32 = 191;
    pub const SHIFT_RIGHT_LOGICAL: u32 = 194;
    pub const SHIFT_RIGHT_ARITHMETIC: u32 = 195;
    pub const SHIFT_LEFT_LOGICAL: u32 = 196;
    pub const BITWISE_OR: u32 = 197;
    pub const BITWISE_XOR: u32 = 198;
    pub const BITWISE_AND: u32 = 199;
    pub const NOT: u32 = 200;
    pub const BIT_FIELD_INSERT: u32 = 201;
    pub const BIT_FIELD_S_EXTRACT: u32 = 202;
    pub const BIT_FIELD_U_EXTRACT: u32 = 203;
    pub const BIT_REVERSE: u32 = 204;
    pub const BIT_COUNT: u32 = 205;
    pub const DP_DX: u32 = 207;
    pub const DP_DY: u32 = 208;
    pub const FWIDTH: u32 = 209;
    pub const DP_DX_FINE: u32 = 210;
    pub const DP_DY_FINE: u32 = 211;
    pub const FWIDTH_FINE: u32 = 212;
    pub const DP_DX_COARSE: u32 = 213;
    pub const DP_DY_COARSE: u32 = 214;
    pub const FWIDTH_COARSE: u32 = 215;
    pub const PHI: u32 = 245;
    pub const LOOP_MERGE: u32 = 246;
    pub const SELECTION_MERGE: u32 = 247;
    pub const LABEL: u32 = 248;
    pub const BRANCH: u32 = 249;
    pub const BRANCH_CONDITIONAL: u32 = 250;
    pub const SWITCH: u32 = 251;
    pub const KILL: u32 = 252;
    pub const RETURN: u32 = 253;
    pub const RETURN_VALUE: u32 = 254;
    pub const UNREACHABLE: u32 = 255;
}

#[derive(Clone, Debug)]
pub struct Instruction {
    pub code: u32,
    /// The type of the result, or 0
    pub type_id: u32,
    /// The number of the result, or 0
    pub result: u32,
    pub words: Vec<u32>,
}

/// Reads the instructions from the bytes of a program, which may be packed with SMOL-V.
pub fn instructions(data: &[u8]) -> Result<Vec<Instruction>> {
    let words = if crate::smolv::is_smolv(data) {
        crate::smolv::decode(data)?
    } else {
        data.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    };
    if words.first() != Some(&MAGIC) {
        return Err(Error::new("no SPIR-V data"));
    }
    let mut result = Vec::new();
    let mut rest = words.get(5..).unwrap_or_default();
    while let Some(&first) = rest.first() {
        let length = (first >> 16) as usize;
        let code = first & 0xFFFF;
        let mut operands = rest.get(1..length).ok_or_else(|| Error::new("SPIR-V instruction behind the end"))?.iter().copied();
        let (has_type, has_result) = crate::smolv::has_type_and_result(code);
        let missing = || Error::new("SPIR-V instruction without a result");
        let type_id = if has_type { operands.next().ok_or_else(missing)? } else { 0 };
        let id = if has_result { operands.next().ok_or_else(missing)? } else { 0 };
        result.push(Instruction { code, type_id, result: id, words: operands.collect() });
        rest = &rest[length..];
    }
    Ok(result)
}

/// The parts of the data of a Vulkan program: the vertex, fragment, hull, domain and geometry program
pub fn stage(data: &[u8], stage: usize) -> Option<&[u8]> {
    let number = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    let (offset, size) = (number(4 + stage * 8)?, number(8 + stage * 8)?);
    data.get(offset..offset.checked_add(size)?).filter(|d| d.len() > 4)
}
