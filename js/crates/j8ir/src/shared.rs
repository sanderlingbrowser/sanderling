//! What machine code shares with the runtime: the memory it is called with, and the tags of a word.

pub const BUF_WORDS: usize = 2048;

pub const ARGS_WORDS: usize = 16;

pub const OBJECT_TAG: u64 = 0xFFF0_0000_0000_0000 | ((j8framework::ValueTag::OBJECT as u64 + 1) << 48);
pub const CONTEXT_TAG: u64 = 0xFFF0_0000_0000_0000 | ((j8framework::ValueTag::CONTEXT as u64 + 1) << 48);
pub const STRING_TAG: u64 = 0xFFF0_0000_0000_0000 | ((j8framework::ValueTag::STRING as u64 + 1) << 48);

/// Where a piece of machine code is entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Enter,
    Osr(usize),
    Native(usize),
}

/// The start of the context machine code runs in.
#[repr(C)]
pub struct Shared {
    pub budget: i64,
    pub pending: u64,
    pub global: u64,
    pub script_scope: u64,
    pub object_proto: u64,
    pub ret: u64,
    pub ret_pc: u64,
    pub acc: u64,
    /// The number of the exit machine code leaves by.
    pub exit: u64,
    pub limit: u64,
    pub epoch: u64,
    pub miss: u64,
    pub stack_floor: u64,
    pub array_proto: u64,
    pub indexed_cache: u64,
    pub string_proto: u64,
    pub chars: u64,
    pub empty: u64,
    pub args: [u64; ARGS_WORDS],
    pub buf: [u64; BUF_WORDS],
}

impl Shared {
    pub const BUDGET: i32 = 0;
    pub const PENDING: i32 = 8;
    pub const GLOBAL: i32 = 16;
    pub const SCRIPT_SCOPE: i32 = 24;
    pub const OBJECT_PROTO: i32 = 32;
    pub const RET: i32 = 40;
    pub const RET_PC: i32 = 48;
    pub const EXIT: i32 = 64;
    pub const EPOCH: i32 = 80;
    pub const MISS: i32 = 88;
    pub const STACK_FLOOR: i32 = 96;
    pub const STRING_PROTO: i32 = 120;
    pub const CHARS: i32 = 128;
    pub const EMPTY: i32 = 136;
    pub const ARGS: i32 = 144;
    pub const BUF: i32 = 272;
}

const _: () = assert!(core::mem::offset_of!(Shared, args) == 144);
const _: () = assert!(core::mem::offset_of!(Shared, exit) == 64 && Shared::EXIT == 64);
const _: () = assert!(core::mem::offset_of!(Shared, buf) == 272);
const _: () = assert!(core::mem::offset_of!(Shared, array_proto) == 104);
const _: () = assert!(core::mem::offset_of!(Shared, indexed_cache) == 112);
const _: () = assert!(core::mem::offset_of!(Shared, string_proto) == 120);
const _: () = assert!(core::mem::offset_of!(Shared, chars) == 128);
const _: () = assert!(core::mem::offset_of!(Shared, empty) == 136);
const _: () = assert!(Shared::ARGS == 144 && Shared::BUF == 272 && Shared::STRING_PROTO == 120 && Shared::CHARS == 128 && Shared::EMPTY == 136);
