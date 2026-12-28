//! ParsaLang bytecode (PBC1) format shared by the host compiler and the
//! no_std kernel VM (`kernel/arch/aarch64/src/vm.rs`).
//!
//! Layout (all integers little-endian):
//!   [0..4]   magic "PBC1"
//!   [4..6]   version u16 = 1
//!   [6..8]   flags u16 = 0
//!   [8..10]  entry function index u16 (0 = main)
//!   [10..12] function count u16
//!   [12..14] global slot count u16
//!   [14..16] string constant count u16
//!   string table: count x (len u16, UTF-8 bytes)
//!   function table: count x (name_len u16, name bytes, nparams u8,
//!                              nlocals u8, code_len u32, code bytes)
//!
//! Instructions are one opcode byte followed by fixed little-endian
//! operands. Jumps are absolute byte offsets within the function's code.

pub const MAGIC: &[u8; 4] = b"PBC1";
pub const VERSION: u16 = 1;

// Opcodes
pub const OP_PUSH_INT: u8 = 0x01; // i64
pub const OP_PUSH_STR: u8 = 0x02; // u16 string index
pub const OP_PUSH_BOOL: u8 = 0x03; // u8 (0/1)
pub const OP_LOAD_LOCAL: u8 = 0x04; // u8 slot
pub const OP_STORE_LOCAL: u8 = 0x05; // u8 slot
pub const OP_LOAD_GLOBAL: u8 = 0x06; // u16 slot
pub const OP_STORE_GLOBAL: u8 = 0x07; // u16 slot
pub const OP_ADD: u8 = 0x08;
pub const OP_SUB: u8 = 0x09;
pub const OP_MUL: u8 = 0x0A;
pub const OP_DIV: u8 = 0x0B;
pub const OP_MOD: u8 = 0x0C;
pub const OP_EQ: u8 = 0x0D;
pub const OP_NE: u8 = 0x0E;
pub const OP_LT: u8 = 0x0F;
pub const OP_LE: u8 = 0x10;
pub const OP_GT: u8 = 0x11;
pub const OP_GE: u8 = 0x12;
pub const OP_NEG: u8 = 0x13;
pub const OP_NOT: u8 = 0x14;
pub const OP_JMP: u8 = 0x15; // u16 absolute offset
pub const OP_JMP_IF_FALSE: u8 = 0x16; // u16 absolute offset
pub const OP_CALL: u8 = 0x17; // u16 function index, u8 nargs
pub const OP_RET: u8 = 0x18;
pub const OP_PRINT: u8 = 0x19;
pub const OP_CONCAT: u8 = 0x1A; // u8 count
pub const OP_POP: u8 = 0x1B;
