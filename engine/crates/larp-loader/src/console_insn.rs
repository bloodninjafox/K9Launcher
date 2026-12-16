//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! A `VirtualQuery` walks every page from the address it is given to the end
//! of that address's region, so it costs the region's size from there: 41 ms
//! at the start of an 8 GiB write-watched heap on a Core Ultra 9 285K, and
//! the title's heaps are that size. A region remembered for 4096 answers
//! meant such a walk for every 256 KiB zeroed a line at a time, and another
//! for each region a loop crossed. Run together, they could hold a frame
//! for seconds: a 2.6 s freeze caught the title's render thread in one. So
//! the working set is asked first ([`resident`]): one call gives the
//! protection of each resident page of the run about to be written, a few
//! microseconds for a hundred pages. `VirtualQuery` is asked only of a page
//! that is not resident, whose protection the working set does not hold.
//!
//! What stays is the fault itself: an exception and the handler's work take
//! 1.6 µs, and the title zeroes with `clzero` some 9,000 times a frame,
//! 280,000 a second, most of a core of its own threads. So once a `clzero`
//! site's first fault is handled, the site is given a jump to code of ours
//! that does the same work ([`patch_site`]). Its first two bytes become a
//! short jump into the `int3` padding before a nearby function, where five
//! bytes jump on to a stub in a page of ours: for a lone `clzero` one that
//! zeroes the line, for the zeroing loop one that runs the whole loop with
//! `rep stosb`. The two bytes change in one atomic store, and no thread can
//! be inside them; the rest of the code is as it was.
//!
//! Where there is no padding in a short jump's reach (the title's memset has
//! none), the jump is written over the instruction itself: `E9` and the
//! first bytes of its displacement over the instruction's own bytes, the
//! displacement's last bytes being the next instruction's first, as they
//! are ([`pun_window`]). The stub is placed where such a displacement
//! points, in a block of ours reserved there; a thread the handler resumes
//! after the instruction finds the next one whole. `rdpru` is given a jump
//! the same way, and `monitorx` and `mwaitx` become, in place, what the
//! handler does for them (a `nop`, a `pause`). A site none of this serves
//! goes on faulting, as before.
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY,
    PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualAlloc, VirtualFree, VirtualProtect,
    VirtualQuery,
};
#[cfg(windows)]
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The most pages one working-set question covers ([`resident`]): 512 KiB,
/// answered in a few microseconds. Its answers take 2 KiB of the faulting
/// thread's stack.
const SPAN_PAGES: usize = 128;
/// In the working set's answer for a page: the bit that says it is
/// resident, and where its protection (`PAGE_*`, modifiers included) lies.
const WS_VALID: usize = 1;
const WS_PROTECTION_SHIFT: u32 = 4;
const WS_PROTECTION_MASK: usize = 0x7ff;
/// The protections that may be written (`PAGE_READWRITE`,
/// `PAGE_EXECUTE_READWRITE`), and the caching modifiers that may go with
/// them (`PAGE_NOCACHE`, `PAGE_WRITECOMBINE`); a guard page may not be.
const WS_READWRITE: u32 = 0x04;
const WS_EXECUTE_READWRITE: u32 = 0x40;
const WS_CACHING: u32 = 0x200 | 0x400;
/// The most `clzero` sites given a jump to code of ours, and the most that
/// could not be given one, remembered ([`patch_site`]). Their tables have
/// a third more slots ([`SITE_BITS`]), so that a lookup ends soon.
const SITES: usize = 3072;
const SITE_BITS: u32 = 12;
const SITE_SLOTS: usize = 1 << SITE_BITS;
/// The most sites tried at all: past it, none is tried again.
const SITE_TRIES: u32 = 2 * SITES as u32;
/// The shortest run of `int3` padding that may hold a jump (its five bytes).
const PAD_MIN: u64 = 5;
/// How far a short jump reaches, back from its end and on from it.
const SHORT_BACK: u64 = 128;
const SHORT_ON: u64 = 127;
/// The length of the stub for a lone `clzero` (`single_stub`), with a 64-bit
/// and with a 32-bit address, and of the loop's (`loop_stub`).
const SINGLE_STUB: usize = 30;
const SINGLE_STUB_32: usize = 29;
const LOOP_STUB: usize = 67;
/// The length of the stub for `rdpru` ([`rdpru_stub`]).
const RDPRU_STUB: usize = 20;
/// The blocks of ours that hold the stubs punned jumps reach
/// ([`pun_code`]), each reserved and committed whole.
const PUN_BLOCK: u64 = 0x1_0000;
/// The kinds of [`Op`], by [`Op::kind`]'s bit, and their names.
const KINDS: usize = 10;
const KIND_NAMES: [&str; KINDS] = [
    "clzero",
    "clzero loop",
    "rdpru",
    "rdpid",
    "monitorx",
    "mwaitx",
    "clwb",
    "extrq",
    "insertq",
    "replaced clwb",
];
/// The faulting addresses [`Hot`] counts, and how far one looks for its
/// slot; the most frequent the summary names.
const HOT_BITS: u32 = 9;
const HOT_SLOTS: usize = 1 << HOT_BITS;
const HOT_PROBES: usize = 32;
const HOT_SAID: usize = 5;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;
/// The count from which those reports are also in the log at its usual
/// level, with the [`summary`].
const INFO_FROM: u64 = 1 << 20;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        _ => None,
    };
    Decoded { op, next, short }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); 4],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); 4],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, at: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(start, end, uses)| *uses > 0 && *start <= at && at < *end)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|s| s.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end, REGION_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, and whether that page is readable.
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [Option<(u64, bool)>; 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [None; 4],
        next: 0,
    };

    fn get(&self, at: u64) -> Option<bool> {
        self.slots
            .iter()
            .flatten()
            .find(|(a, _)| *a == at)
            .map(|(_, readable)| *readable)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = Some((at, readable));
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// What the working set says of a run of pages, from its first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resident {
    /// The first page is resident and may be written, as may every page
    /// before this end.
    Writable(u64),
    /// The first page is resident and may not be written.
    Not,
    /// The first page is not resident: the working set does not hold its
    /// protection.
    Unknown,
}

/// The run of pages from `first` (a page's address), from the working
/// set's answer for each page, in order.
fn resident_run(first: u64, answers: impl IntoIterator<Item = usize>) -> Resident {
    let writable = |a: usize| {
        let protect = ((a >> WS_PROTECTION_SHIFT) & WS_PROTECTION_MASK) as u32 & !WS_CACHING;
        a & WS_VALID != 0 && (protect == WS_READWRITE || protect == WS_EXECUTE_READWRITE)
    };
    let mut pages = answers.into_iter();
    let Some(head) = pages.next() else {
        return Resident::Unknown;
    };
    if head & WS_VALID == 0 {
        return Resident::Unknown;
    }
    if !writable(head) {
        return Resident::Not;
    }
    let run = 1 + pages.take_while(|&a| writable(a)).count() as u64;
    Resident::Writable(first.saturating_add(run * PAGE))
}

/// Where five bytes near the `clzero` at `site` can hold the jump on to
/// code of ours: in a run of at least [`PAD_MIN`] `int3` bytes that ends on
/// a 16-byte boundary (the padding before a function, which nothing runs),
/// within reach of a short jump that ends at `site + 2`, in pages that are
/// code (`code` of an address), and clear of the five bytes from each slot
/// in `taken`. `window` holds the bytes from `from`; a run that its end
/// cuts is not known to end on a boundary and is passed over.
fn padding_slot(site: u64, from: u64, window: &[u8], code: impl Fn(u64) -> bool, taken: &[u64]) -> Option<u64> {
    let origin = site.checked_add(2)?;
    let (lowest, highest) = (origin.saturating_sub(SHORT_BACK), origin.saturating_add(SHORT_ON));
    let mut i = 0;
    while i < window.len() {
        if window[i] != 0xCC {
            i += 1;
            continue;
        }
        let start = i;
        while i < window.len() && window[i] == 0xCC {
            i += 1;
        }
        let (run_start, run_end) = (from + start as u64, from + i as u64);
        if i == window.len() || run_end - run_start < PAD_MIN || run_end % 16 != 0 {
            continue;
        }
        let mut slot = run_start.max(lowest);
        while slot + 5 <= run_end && slot <= highest {
            let clear = taken.iter().all(|&t| slot + 5 <= t || t + 5 <= slot);
            if clear && code(slot) && code(slot + 4) {
                return Some(slot);
            }
            slot += 1;
        }
    }
    None
}

/// Appends a jump from the end of `stub` (which will lie at `at`) to `to`:
/// None when a 32-bit displacement does not reach.
fn jump_to(mut stub: Vec<u8>, at: u64, to: u64) -> Option<Vec<u8>> {
    let end = i128::from(at) + stub.len() as i128 + 5;
    let displacement = i32::try_from(i128::from(to) - end).ok()?;
    stub.push(0xE9);
    stub.extend_from_slice(&displacement.to_le_bytes());
    Some(stub)
}

/// The stub, to lie at `at`, for a lone `clzero` (`addr32`: its address is
/// EAX) whose next instruction is at `back`: zeroes the 64-byte line that
/// holds the address, as `clzero` does, leaves every register and flag as
/// it found them (four pushes below RSP, which Windows' x64 code allows),
/// and jumps back.
fn single_stub(at: u64, back: u64, addr32: bool) -> Option<Vec<u8>> {
    let mut stub = vec![0x50, 0x51, 0x57, 0x9C]; // push rax; push rcx; push rdi; pushfq
    if addr32 {
        stub.extend_from_slice(&[0x89, 0xC7]); // mov edi, eax
    } else {
        stub.extend_from_slice(&[0x48, 0x89, 0xC7]); // mov rdi, rax
    }
    stub.extend_from_slice(&[
        0x48, 0x83, 0xE7, 0xC0, // and rdi, -64
        0x31, 0xC0, // xor eax, eax
        0xB9, 0x40, 0x00, 0x00, 0x00, // mov ecx, 64
        0xFC, // cld
        0xF3, 0xAA, // rep stosb
        0x9D, 0x5F, 0x59, 0x58, // popfq; pop rdi; pop rcx; pop rax
    ]);
    jump_to(stub, at, back)
}

/// The stub, to lie at `at`, for the zeroing loop (`clzero`, `add rax, 40h`,
/// `cmp rax, limit`, `jb` back) whose `jb` ends at `end`: the loop's
/// iterations from RAX in one `rep stosb`, as [`zero_loop_run`] counts them
/// (one when RAX is not below the limit), then the loop's own last `cmp`,
/// so RAX and the flags are what the loop leaves; when RAX wrapped and is
/// still below, it goes round again, as the loop would. RCX, RDX and RDI
/// are kept on the stack meanwhile, and the direction flag is left clear,
/// as Windows' x64 code keeps it. None for a limit in RAX or RSP (the
/// pushes move RSP).
fn loop_stub(at: u64, limit: usize, end: u64) -> Option<Vec<u8>> {
    if limit == 0 || limit == 4 || limit > 15 {
        return None;
    }
    // REX.W, and REX.R for a limit in R8 to R15 (the ModRM reg field).
    let rex = if limit >= 8 { 0x4C } else { 0x48 };
    let reg = ((limit & 7) as u8) << 3;
    let stub = vec![
        0x57, 0x51, 0x52, // push rdi; push rcx; push rdx
        rex, 0x89, 0xC1 | reg, // mov rcx, limit
        0x48, 0x89, 0xC7, // mov rdi, rax
        0x48, 0x83, 0xE7, 0xC0, // and rdi, -64
        0x48, 0x29, 0xC1, // sub rcx, rax
        0x76, 0x0A, // jbe one
        0x48, 0x83, 0xC1, 0x3F, // add rcx, 63
        0x48, 0xC1, 0xE9, 0x06, // shr rcx, 6: the lines
        0xEB, 0x05, // jmp lines
        0xB9, 0x01, 0x00, 0x00, 0x00, // one: mov ecx, 1
        0x48, 0x89, 0xCA, // lines: mov rdx, rcx
        0x48, 0xC1, 0xE1, 0x06, // shl rcx, 6: the bytes
        0x50, 0x31, 0xC0, // push rax; xor eax, eax
        0xFC, 0xF3, 0xAA, // cld; rep stosb
        0x58, // pop rax
        0x48, 0xC1, 0xE2, 0x06, // shl rdx, 6
        0x48, 0x01, 0xD0, // add rax, rdx
        0x5A, 0x59, 0x5F, // pop rdx; pop rcx; pop rdi
        rex, 0x39, 0xC0 | reg, // cmp rax, limit
        0x72, 0xC2, // jb (the stub's start)
    ];
    jump_to(stub, at, end)
}

/// The stub, to lie at `at`, for `rdpru` whose next instruction is at
/// `back`: MPERF and APERF (ECX 0 and 1) as the time-stamp counter, which
/// runs at about MPERF's rate; any other register as zero; in EDX:EAX, as
/// `rdpru` leaves them. The flags are kept.
fn rdpru_stub(at: u64, back: u64) -> Option<Vec<u8>> {
    let stub = vec![
        0x9C, // pushfq
        0x83, 0xF9, 0x01, // cmp ecx, 1
        0x77, 0x04, // ja zero
        0x0F, 0x31, // rdtsc
        0xEB, 0x04, // jmp done
        0x31, 0xC0, // zero: xor eax, eax
        0x31, 0xD2, // xor edx, edx
        0x9D, // done: popfq
    ];
    jump_to(stub, at, back)
}

/// The stub for `op`, to lie at `at`, which goes on at `next` (after the
/// instruction, or after a loop's `jb`), and its length.
fn stub_for(op: Op, at: u64, next: u64) -> Option<Vec<u8>> {
    match op {
        Op::Clzero { addr32 } => single_stub(at, next, addr32),
        Op::ZeroLoop { limit } => loop_stub(at, limit, next),
        Op::Rdpru => rdpru_stub(at, next),
        _ => None,
    }
}

fn stub_len(op: Op) -> Option<usize> {
    match op {
        Op::Clzero { addr32: true } => Some(SINGLE_STUB_32),
        Op::Clzero { addr32: false } => Some(SINGLE_STUB),
        Op::ZeroLoop { .. } => Some(LOOP_STUB),
        Op::Rdpru => Some(RDPRU_STUB),
        _ => None,
    }
}

/// For a jump over the `len` bytes of an instruction at `site` (`E9` and
/// its displacement's first `len - 1` bytes) that leaves `following`, the
/// bytes after it, as they are: the first and last address where the code
/// it reaches may begin, its displacement's last `5 - len` bytes being
/// those (a punned jump). None for a length other than 3 or 4, too few
/// bytes following, or a range outside the user address space.
fn pun_window(site: u64, len: usize, following: &[u8]) -> Option<(u64, u64)> {
    if !(3..=4).contains(&len) {
        return None;
    }
    let kept = 5 - len;
    let mut top = [0u8; 4];
    top[4 - kept..].copy_from_slice(following.get(..kept)?);
    let base = i32::from_le_bytes(top);
    let span = 1i128 << (8 * (len - 1));
    let lo = i128::from(site) + 5 + i128::from(base);
    let hi = lo + span - 1;
    (lo >= 0x1_0000 && hi < 0x7FFF_0000_0000).then_some((lo as u64, hi as u64))
}

/// The bytes of the punned jump at `site` over `len` bytes to `to`
/// ([`pun_window`]): None when `to` is outside the window.
fn pun_bytes(site: u64, len: usize, following: &[u8], to: u64) -> Option<Vec<u8>> {
    let (lo, hi) = pun_window(site, len, following)?;
    if !(lo..=hi).contains(&to) {
        return None;
    }
    let displacement = i32::try_from(i128::from(to) - i128::from(site) - 5).ok()?.to_le_bytes();
    if displacement[len - 1..] != following[..5 - len] {
        return None;
    }
    let mut bytes = vec![0xE9];
    bytes.extend_from_slice(&displacement[..len - 1]);
    Some(bytes)
}

/// How a site reaches its stub ([`patch_locked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// A short jump into `int3` padding, which jumps on.
    Padding,
    /// A jump written over the instruction ([`pun_window`]).
    Punned,
}

/// Counts of faulting addresses (diagnostics): open addressing, filled by
/// any thread with a compare-exchange; an address that finds no slot in
/// [`HOT_PROBES`] is not counted.
#[cfg(windows)]
struct Hot {
    sites: [AtomicU64; HOT_SLOTS],
    counts: [AtomicU64; HOT_SLOTS],
    kinds: [AtomicU32; HOT_SLOTS],
}

#[cfg(windows)]
impl Hot {
    const fn new() -> Self {
        Self {
            sites: [const { AtomicU64::new(0) }; HOT_SLOTS],
            counts: [const { AtomicU64::new(0) }; HOT_SLOTS],
            kinds: [const { AtomicU32::new(0) }; HOT_SLOTS],
        }
    }

    fn slot(&self, site: u64, insert: bool) -> Option<usize> {
        let mut i = (site.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - HOT_BITS)) as usize;
        for _ in 0..HOT_PROBES {
            let now = self.sites[i].load(Relaxed);
            if now == site {
                return Some(i);
            }
            if now == 0 {
                if !insert {
                    return None;
                }
                match self.sites[i].compare_exchange(0, site, Relaxed, Relaxed) {
                    Ok(_) => return Some(i),
                    Err(won) if won == site => return Some(i),
                    Err(_) => {}
                }
            }
            i = (i + 1) % HOT_SLOTS;
        }
        None
    }

    fn note(&self, site: u64, kind: u32) {
        if let Some(i) = self.slot(site, true) {
            self.kinds[i].store(kind, Relaxed);
            self.counts[i].fetch_add(1, Relaxed);
        }
    }

    #[cfg(test)]
    fn count(&self, site: u64) -> u64 {
        self.slot(site, false).map_or(0, |i| self.counts[i].load(Relaxed))
    }

    /// The `n` most frequent: address, count and kind.
    fn top(&self, n: usize) -> Vec<(u64, u64, u32)> {
        let mut all: Vec<(u64, u64, u32)> = (0..HOT_SLOTS)
            .map(|i| (self.sites[i].load(Relaxed), self.counts[i].load(Relaxed), self.kinds[i].load(Relaxed)))
            .filter(|&(site, count, _)| site != 0 && count != 0)
            .collect();
        all.sort_unstable_by_key(|&(_, count, _)| std::cmp::Reverse(count));
        all.truncate(n);
        all
    }
}

#[cfg(windows)]
thread_local! {
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
}

/// Exceptions handled (diagnostics).
#[cfg(windows)]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(windows)]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Time spent in those questions, in all and in the longest, in
/// nanoseconds (diagnostics).
#[cfg(windows)]
static QUERY_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static QUERY_MAX_NS: AtomicU64 = AtomicU64::new(0);
/// Questions to the working set ([`resident`]; diagnostics).
#[cfg(windows)]
static RESIDENT_ASKED: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(windows)]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(windows)]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// A thread is replacing a `clwb` (see [`jump_over`]).
#[cfg(windows)]
static REPLACING: AtomicBool = AtomicBool::new(false);
/// Sites given a jump to code of ours ([`patch_site`]), and sites that
/// could not be given one; the padding the jumps went through, used under
/// [`REPLACING`].
#[cfg(windows)]
static PATCHED: Sites = Sites::new();
#[cfg(windows)]
static REFUSED: Sites = Sites::new();
#[cfg(windows)]
static TAKEN: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
/// Sites tried, given a jump and refused one (see [`SITE_TRIES`]).
#[cfg(windows)]
static TRIES: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static SITES_PATCHED: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static SITES_REFUSED: AtomicU32 = AtomicU32::new(0);
/// Lone `clzero`s and zeroing loops the handler did (diagnostics).
#[cfg(windows)]
static SINGLES: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static LOOPS: AtomicU64 = AtomicU64::new(0);
/// Exceptions handled by kind ([`KIND_NAMES`]), `clzero`s declined (a line
/// that may not be written, left to the next handler), the faulting
/// addresses ([`Hot`]), sites given a punned jump, and waits replaced
/// ([`replace_wait`]) (diagnostics).
#[cfg(windows)]
static BY_KIND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
#[cfg(windows)]
static DECLINED: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static HOT: Hot = Hot::new();
#[cfg(windows)]
static SITES_PUNNED: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static WAITS_REPLACED: AtomicU32 = AtomicU32::new(0);
/// The blocks of ours punned jumps reach: start and bytes used. Under
/// [`REPLACING`].
#[cfg(windows)]
static PUN_BLOCKS: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(windows)]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let mut bytes = [0u8; WINDOW];
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from.
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), room) };
    let mut decoded = classify(bytes.get(..room).unwrap_or(&[]), rip);
    if decoded.short && room < WINDOW && next_page_readable(rip) {
        // SAFETY: the rest of the window lies in the page after `Rip`'s,
        // which Windows said is readable.
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&bytes, rip);
    }
    let Some(op) = decoded.op else {
        // A thread that faulted on a `clzero` just before another gave the
        // site its jump ([`patch_site`]) finds the jump: it resumes at the
        // same address, which now jumps.
        return if PATCHED.contains(rip) { -1 } else { 0 };
    };
    // SAFETY: forwarded from the caller.
    if !unsafe { apply(ctx, op, decoded.next) } {
        if matches!(op, Op::Clzero { .. } | Op::ZeroLoop { .. }) {
            DECLINED.fetch_add(1, Relaxed);
        }
        return 0;
    }
    let (name, bit) = op.kind();
    let kind = bit.trailing_zeros();
    if let Some(n) = BY_KIND.get(kind as usize) {
        n.fetch_add(1, Relaxed);
    }
    HOT.note(rip, kind);
    match op {
        Op::Clzero { .. } => {
            SINGLES.fetch_add(1, Relaxed);
            patch_site(rip, op, decoded.next);
        }
        Op::ZeroLoop { .. } => {
            LOOPS.fetch_add(1, Relaxed);
            patch_site(rip, op, decoded.next);
        }
        Op::Rdpru => patch_site(rip, op, decoded.next),
        _ => {}
    }
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(
            site = crate::crash::locate(rip as usize),
            "console instruction: emulating {name} (the first of its kind)"
        );
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        tracing::debug!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            memory_query_ms = QUERY_NS.load(Relaxed) / 1_000_000,
            working_set_questions = RESIDENT_ASKED.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions"
        );
        if count >= INFO_FROM {
            tracing::info!("larp: {}", summary());
        }
    }
    -1
}

/// The exceptions handled so far (for a stack dump: those of a span).
#[cfg(windows)]
pub(crate) fn emulated() -> u64 {
    EMULATED.load(Relaxed)
}

/// The counts so far, for a stack dump: what the handler did, the
/// addresses that fault most, and what it asked Windows and how long that
/// took.
#[cfg(windows)]
pub(crate) fn summary() -> String {
    let kinds: Vec<String> = KIND_NAMES
        .iter()
        .zip(&BY_KIND)
        .filter_map(|(name, n)| Some(n.load(Relaxed)).filter(|&n| n != 0).map(|n| format!("{n} {name}")))
        .collect();
    let hot: Vec<String> = HOT
        .top(HOT_SAID)
        .into_iter()
        .map(|(site, n, kind)| {
            let name = KIND_NAMES.get(kind as usize).unwrap_or(&"?");
            format!("{n} {name} at {}", crate::crash::locate(site as usize))
        })
        .collect();
    format!(
        "console instructions: {} emulated ({}), {} MiB zeroed by the handler, {} clzero declined; \
         most frequent: {}; sites given a jump to code of ours: {} ({} jumps over the instruction), \
         {} left to fault; waits replaced in place: {}; \
         {} working-set questions; {} VirtualQuery calls, {:.1} ms in them (longest {:.2} ms)",
        EMULATED.load(Relaxed),
        if kinds.is_empty() { "none".to_string() } else { kinds.join(", ") },
        ZEROED.load(Relaxed) >> 20,
        DECLINED.load(Relaxed),
        if hot.is_empty() { "none".to_string() } else { hot.join(", ") },
        SITES_PATCHED.load(Relaxed),
        SITES_PUNNED.load(Relaxed),
        SITES_REFUSED.load(Relaxed),
        WAITS_REPLACED.load(Relaxed),
        RESIDENT_ASKED.load(Relaxed),
        QUERIES.load(Relaxed),
        QUERY_NS.load(Relaxed) as f64 / 1e6,
        QUERY_MAX_NS.load(Relaxed) as f64 / 1e6,
    )
}

/// Does `op`'s work on `ctx`, `next` the address after it. False when it
/// cannot be done (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line, line + LINE).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            // SAFETY: forwarded from the caller.
            return unsafe { zero(ctx, limit, next) };
        }
        Op::Rdpru => {
            // MPERF and APERF as the time-stamp counter, which runs at
            // about MPERF's rate, as the stub reads them ([`rdpru_stub`]);
            // any other register reads as zero.
            let value = if ctx.Rcx as u32 <= 1 {
                // SAFETY: reads the time-stamp counter.
                unsafe { core::arch::x86_64::_rdtsc() }
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx => replace_wait(ctx.Rip, next, op),
        Op::Mwaitx => {
            std::hint::spin_loop();
            replace_wait(ctx.Rip, next, op);
        }
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(src) => match xmm.get(src) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            // SAFETY: as above.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    ctx.Rip = next;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(windows)]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line, limit.max(line + LINE)) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else { return false };
    ZEROED.fetch_add(zeroed, Relaxed);
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(windows)]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

/// What Windows says of the region that holds `at`.
#[cfg(windows)]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    let began = std::time::Instant::now();
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    let known = unsafe { VirtualQuery(at as *const _, &mut info, size) } != 0;
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    QUERY_NS.fetch_add(ns, Relaxed);
    QUERY_MAX_NS.fetch_max(ns, Relaxed);
    known.then_some(info)
}

/// What the working set says of the pages from `at`'s to the one holding
/// `want - 1` ([`SPAN_PAGES`] at most): one call, which costs the pages
/// asked about, not the size of their region.
#[cfg(windows)]
fn resident(at: u64, want: u64) -> Resident {
    let first = at & !(PAGE - 1);
    let pages = (want.saturating_sub(first).div_ceil(PAGE) as usize).clamp(1, SPAN_PAGES);
    // SAFETY: plain data: a null address and empty attributes per entry.
    let mut asked: [PSAPI_WORKING_SET_EX_INFORMATION; SPAN_PAGES] = unsafe { std::mem::zeroed() };
    let mut address = first;
    for entry in asked.iter_mut().take(pages) {
        entry.VirtualAddress = address as *mut _;
        address = address.wrapping_add(PAGE);
    }
    RESIDENT_ASKED.fetch_add(1, Relaxed);
    let bytes = (pages * std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
    // SAFETY: the first `pages` entries name the pages asked about; the
    // call fills in their attributes, in this process, and reads no page.
    if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), bytes) } == 0 {
        return Resident::Unknown;
    }
    // SAFETY: every bit pattern of the union is a valid `Flags`.
    resident_run(first, asked.iter().take(pages).map(|e| unsafe { e.VirtualAttributes.Flags }))
}

/// The protection of the page at `page` if it is resident.
#[cfg(windows)]
fn resident_protection(page: u64) -> Option<u32> {
    // SAFETY: plain data.
    let mut asked: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
    asked.VirtualAddress = page as *mut _;
    RESIDENT_ASKED.fetch_add(1, Relaxed);
    let bytes = std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>() as u32;
    // SAFETY: as in `resident`, for one page.
    if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), (&raw mut asked).cast(), bytes) } == 0 {
        return None;
    }
    // SAFETY: as in `resident`.
    let answer = unsafe { asked.VirtualAttributes.Flags };
    (answer & WS_VALID != 0).then_some(((answer >> WS_PROTECTION_SHIFT) & WS_PROTECTION_MASK) as u32)
}

/// Whether memory of this protection (`PAGE_*`, modifiers included) may be
/// read: committed memory's protection; a guard page may not.
#[cfg(windows)]
fn protection_readable(protect: u32) -> bool {
    let readable = [
        PAGE_READONLY,
        PAGE_READWRITE,
        PAGE_WRITECOPY,
        PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY,
    ];
    protect & PAGE_GUARD == 0 && readable.contains(&(protect & 0xff))
}

/// The end of a writable run of memory that holds `at`, or None if `at`
/// may not be written. `want` is where the caller's writing would end:
/// the working set is asked about the pages up to there. Writable:
/// committed, read-write or execute-read-write (a caching modifier aside;
/// a guard page is not). Asks Windows only when the thread remembers no
/// such run, and `VirtualQuery` only when `at`'s page is not resident.
#[cfg(windows)]
fn writable_end(at: u64, want: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| {
        let mut regions = r.get();
        let end = regions.find(at);
        r.set(regions);
        end
    });
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    match resident(at, want) {
        Resident::Writable(end) => {
            let start = at & !(PAGE - 1);
            let _ = REGIONS.try_with(|r| {
                let mut regions = r.get();
                regions.remember(start, end);
                r.set(regions);
            });
            return Some(end);
        }
        Resident::Not => return None,
        Resident::Unknown => {}
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(start, end);
        r.set(regions);
    });
    Some(end)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(windows)]
fn next_page_readable(rip: u64) -> bool {
    if let Ok(Some(readable)) = ANSWERS.try_with(|a| a.get().get(rip)) {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    // A resident page is committed: its protection says it all. The code
    // runs through the title's image, whose sections are long regions.
    let readable = match resident_protection(page) {
        Some(protect) => protection_readable(protect),
        None => query(page)
            .is_some_and(|info| info.State == MEM_COMMIT && protection_readable(info.Protect)),
    };
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]); that
/// needs them inside one aligned 8-byte word, as they are at seven addresses
/// of eight. One thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(windows)]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    // `EB rel8`: the displacement counts from the jump's end.
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if at & 7 == 7 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    // SAFETY: forwarded from the caller; the flag is held.
    let replaced = unsafe { short_jump(at, displacement) };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

/// Writes a short jump (`EB displacement`) over the two bytes at `at`
/// ([`write_code`]).
///
/// # Safety
/// As [`write_code`].
#[cfg(windows)]
unsafe fn short_jump(at: u64, displacement: i8) -> bool {
    // SAFETY: forwarded from the caller.
    unsafe { write_code(at, &[0xEB, displacement as u8]) }
}

/// Writes `bytes` (at most 8) over the code at `at` in one atomic store of
/// the aligned word that holds them, so a thread running the code sees what
/// was there or the new bytes. False where they are not in one aligned
/// word or cannot be made writable: the code is then as it was. The caller
/// holds [`REPLACING`], so that each writer gives the page back the
/// protection it found.
///
/// # Safety
/// The bytes at `at` begin an instruction of the process's code that no
/// thread is past the first byte of, and they make code that does what
/// was there for every thread that runs it, from `at` or from any address
/// after them.
#[cfg(windows)]
unsafe fn write_code(at: u64, bytes: &[u8]) -> bool {
    let word = at & !7;
    let offset = (at - word) as usize;
    if bytes.is_empty() || offset + bytes.len() > 8 {
        return false;
    }
    let (mut value, mut mask) = (0u64, 0u64);
    for (i, &b) in bytes.iter().enumerate() {
        let shift = 8 * (offset + i);
        value |= u64::from(b) << shift;
        mask |= 0xff << shift;
    }
    let mut old = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the store is atomic.
    unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | value));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, bytes.len());
        }
        writable
    }
}

/// `nop dword [rax]`: the replacement of a `monitorx` (0F 01 FA), and of
/// an `mwaitx` (0F 01 FB) that begins in the last byte of an aligned word.
/// Its first byte is theirs.
#[cfg(windows)]
const WAIT_NOP: [u8; 3] = [0x0F, 0x1F, 0x00];

/// `monitorx` or `mwaitx` (`op`) at `site`, ending at `next`, becomes in
/// place what the handler does for it, so that it faults no more: a
/// 3-byte `nop`, or `pause` and `nop`. One that begins in the last byte of
/// an aligned word becomes a `nop` by its last two bytes alone, which share
/// the next word ([`WAIT_NOP`]); one of another length, or otherwise across
/// two words, becomes a short jump over it. Once per site, listed in
/// [`PATCHED`] first (for a thread that faulted on it before the new bytes
/// are there); left to a later fault while another thread replaces code.
#[cfg(windows)]
fn replace_wait(site: u64, next: u64, op: Op) {
    use std::sync::atomic::Ordering::{Acquire, Release};
    if PATCHED.contains(site) || PATCHED.full() || REPLACING.swap(true, Acquire) {
        return;
    }
    if !PATCHED.contains(site) && PATCHED.add(site) {
        let len = next.saturating_sub(site);
        let bytes: &[u8] = match op {
            Op::Monitorx => &WAIT_NOP,
            _ => &[0xF3, 0x90, 0x90],
        };
        // SAFETY: the instruction the handler just did, which faults on
        // this processor; the flag is held. Its replacement does what the
        // handler does for it.
        let replaced = unsafe {
            if len == 3 && (site & 7) + 3 <= 8 {
                write_code(site, bytes)
            } else if len == 3 && site & 7 == 7 {
                // The first byte alone in one aligned word, the other two
                // in the next: a `nop` keeps the first byte (0F) and
                // changes only the two that share a word, in one store.
                // (An `mwaitx` loses its pause: a spin without one.)
                write_code(site + 1, &WAIT_NOP[1..])
            } else {
                (2..=129).contains(&len) && short_jump(site, (len - 2) as i8)
            }
        };
        if replaced {
            let n = WAITS_REPLACED.fetch_add(1, Relaxed) + 1;
            if n <= 16 {
                tracing::info!(
                    site = crate::crash::locate(site as usize),
                    n,
                    "console instruction: {} replaced in place, and faults no more there",
                    op.kind().0
                );
            }
        }
    }
    REPLACING.store(false, Release);
}

/// `len` bytes of code of ours that begin in `[lo, hi]`, holding what
/// `code` makes for the address they begin at, in blocks of [`PUN_BLOCK`]
/// bytes reserved where windows fall and shared by the stubs that fit.
/// None when no block there can be had (the memory is taken) or `code`
/// makes nothing. Under [`REPLACING`].
#[cfg(windows)]
fn pun_code(lo: u64, hi: u64, len: usize, code: impl FnOnce(u64) -> Option<Vec<u8>>) -> Option<u64> {
    let room = (len as u64).next_multiple_of(16);
    let fits = |base: u64, used: u64| {
        let at = (base + used).max(lo).next_multiple_of(16);
        (at <= hi && at + room <= base + PUN_BLOCK).then_some(at)
    };
    let mut blocks = PUN_BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = blocks.iter().enumerate().find_map(|(i, &(base, used))| fits(base, used).map(|at| (i, at)));
    if found.is_none() {
        let first = lo & !(PUN_BLOCK - 1);
        for base in [first, first + PUN_BLOCK] {
            let Some(at) = fits(base, 0) else { continue };
            // SAFETY: reserves and commits a block at an address of our
            // choosing, or nothing; one placed elsewhere is given back.
            let got = unsafe {
                VirtualAlloc(base as *const _, PUN_BLOCK as usize, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READ)
            };
            if got as u64 == base {
                blocks.push((base, 0));
                found = Some((blocks.len() - 1, at));
                break;
            }
            if !got.is_null() {
                // SAFETY: the allocation just made, not ours to keep.
                unsafe { VirtualFree(got, 0, MEM_RELEASE) };
            }
        }
    }
    let (index, at) = found?;
    let bytes = code(at).filter(|b| b.len() == len)?;
    // SAFETY: our block, executable whenever code in it can run; `room`
    // bytes from `at` are unused in it.
    unsafe {
        let mut was = 0u32;
        if VirtualProtect(at as *const _, len, PAGE_EXECUTE_READWRITE, &mut was) == 0 {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, len);
        VirtualProtect(at as *const _, len, PAGE_EXECUTE_READ, &mut was);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, len);
    }
    let base = blocks[index].0;
    blocks[index].1 = at + room - base;
    Some(at)
}

/// A set of code addresses (never 0) that only grows: any thread looks an
/// address up, without a lock; addresses are added under [`REPLACING`]
/// only. Open addressing in [`SITE_SLOTS`] slots, at most [`SITES`] of them
/// filled, so a lookup always meets an empty slot.
#[cfg(windows)]
struct Sites {
    slots: [AtomicU64; SITE_SLOTS],
    len: AtomicU32,
}

#[cfg(windows)]
impl Sites {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; SITE_SLOTS],
            len: AtomicU32::new(0),
        }
    }

    /// The slot `site`'s probe starts at (Fibonacci hashing).
    fn home(site: u64) -> usize {
        (site.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SITE_BITS)) as usize
    }

    fn contains(&self, site: u64) -> bool {
        let mut i = Self::home(site);
        loop {
            match self.slots[i].load(std::sync::atomic::Ordering::Acquire) {
                0 => return false,
                v if v == site => return true,
                _ => i = (i + 1) % SITE_SLOTS,
            }
        }
    }

    fn full(&self) -> bool {
        self.len.load(Relaxed) as usize >= SITES
    }

    /// Adds `site` (under [`REPLACING`]); false when it is not in the set
    /// and the set is full.
    fn add(&self, site: u64) -> bool {
        if site == 0 {
            return false;
        }
        let mut i = Self::home(site);
        loop {
            match self.slots[i].load(Relaxed) {
                0 if self.full() => return false,
                0 => {
                    self.slots[i].store(site, std::sync::atomic::Ordering::Release);
                    self.len.fetch_add(1, Relaxed);
                    return true;
                }
                v if v == site => return true,
                _ => i = (i + 1) % SITE_SLOTS,
            }
        }
    }
}

/// Whether the page at `page` is code that may be read: committed,
/// executable and readable.
#[cfg(windows)]
fn readable_code(page: u64) -> bool {
    let protect = match resident_protection(page) {
        Some(protect) => Some(protect),
        None => query(page).filter(|info| info.State == MEM_COMMIT).map(|info| info.Protect),
    };
    protect.is_some_and(|p| {
        p & PAGE_GUARD == 0
            && [PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY].contains(&(p & 0xff))
    })
}

/// Gives the `clzero` that just faulted at `site` (`op`, done; `next`, the
/// address after it, or after the loop's `jb`) a jump to code of ours that
/// does its work, so that it faults no more. Once per site: one given its
/// jump, or found unable to have one, is not tried again, and none is once
/// [`SITE_TRIES`] were. While another thread replaces code, the site is
/// left to a later fault.
#[cfg(windows)]
fn patch_site(site: u64, op: Op, next: u64) {
    use std::sync::atomic::Ordering::{Acquire, Release};
    if PATCHED.contains(site) || REFUSED.contains(site) || TRIES.load(Relaxed) >= SITE_TRIES {
        return;
    }
    if REPLACING.swap(true, Acquire) {
        return;
    }
    if !PATCHED.contains(site) && !REFUSED.contains(site) {
        let kind = op.kind().0;
        // SAFETY: `site` begins the `clzero` the handler just did, in code
        // of the process; the flag is held.
        match unsafe { patch_locked(site, op, next) } {
            Ok((stub, via)) => {
                TRIES.fetch_add(1, Relaxed);
                let n = SITES_PATCHED.fetch_add(1, Relaxed) + 1;
                if via == Via::Punned {
                    SITES_PUNNED.fetch_add(1, Relaxed);
                }
                if n <= 32 {
                    let how = match via {
                        Via::Padding => "through padding",
                        Via::Punned => "written over it",
                    };
                    tracing::info!(
                        site = crate::crash::locate(site as usize),
                        stub = format_args!("{stub:#x}"),
                        n,
                        "console instruction: {kind} now jumps to code of ours ({how}), and faults no more there"
                    );
                }
                if n.is_power_of_two() {
                    tracing::info!("larp: {}", summary());
                }
            }
            Err(Refusal::Later) => {}
            Err(Refusal::Never(why)) => {
                TRIES.fetch_add(1, Relaxed);
                let _ = REFUSED.add(site);
                let n = SITES_REFUSED.fetch_add(1, Relaxed) + 1;
                if n <= 16 {
                    tracing::info!(
                        site = crate::crash::locate(site as usize),
                        n,
                        "console instruction: {kind} left to fault: {why}"
                    );
                }
            }
        }
    }
    REPLACING.store(false, Release);
}

/// Why [`patch_locked`] gave a site no jump.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Nothing was changed, and a later fault may try again.
    Later,
    /// The site cannot have one, for this reason.
    Never(&'static str),
}

/// [`patch_site`]'s work, under [`REPLACING`]: the stub's address and how
/// the site reaches it, or why it cannot. Through `int3` padding in a short
/// jump's reach where there is some ([`padding_slot`]); else by a jump
/// written over the instruction ([`pun_window`]). In order: the stub, the
/// padding's jump on to it, the site's place in [`PATCHED`] (for a thread
/// that faulted on it before the jump is there), then the site's bytes.
///
/// # Safety
/// `site` begins the instruction `op` names (prefixes included) in the
/// process's code; it faults on this processor, so no thread is ever past
/// its first byte. `next` is where the handler resumes after it.
#[cfg(windows)]
unsafe fn patch_locked(site: u64, op: Op, next: u64) -> Result<(u64, Via), Refusal> {
    use Refusal::Never;
    if PATCHED.full() {
        return Err(Never("the table of sites given a jump is full"));
    }
    let stub_len = stub_len(op).ok_or(Never("no stub does what it does"))?;
    if let Op::ZeroLoop { limit } = op
        && loop_stub(0, limit, 0).is_none()
    {
        return Err(Never("its loop's limit is in RAX or RSP"));
    }
    let from = (site + 2).saturating_sub(SHORT_BACK);
    let to = site + 2 + SHORT_ON + 5;
    let pages = [from & !(PAGE - 1), (to - 1) & !(PAGE - 1)];
    let readable = [readable_code(pages[0]), pages[1] == pages[0] || readable_code(pages[1])];
    let code = |at: u64| pages.iter().zip(readable).any(|(&p, ok)| ok && p == at & !(PAGE - 1));
    let mut window = [0u8; (SHORT_BACK + SHORT_ON + 5) as usize];
    let n = ((to - from) as usize).min(window.len());
    for (i, byte) in window.iter_mut().take(n).enumerate() {
        let at = from + i as u64;
        if code(at) {
            // SAFETY: a byte of a page that is readable code.
            *byte = unsafe { (at as *const u8).read() };
        }
    }
    let at_site = (site - from) as usize;
    let ins = Decoder::with_ip(64, window.get(at_site..n).unwrap_or(&[]), site, DecoderOptions::NONE).decode();
    let expected = match op {
        Op::Clzero { .. } | Op::ZeroLoop { .. } => matches!(ins.code(), Code::Clzeroq | Code::Clzerod),
        Op::Rdpru => ins.code() == Code::Rdpru,
        _ => false,
    };
    let len = ins.len();
    if !expected || !code(site) || !code(site + len as u64 + 1) {
        return Err(Never("its bytes are not the instruction the handler did"));
    }
    let taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if site & 7 != 7
        && let Some(slot) = padding_slot(site, from, &window[..n], code, &taken)
    {
        let short =
            i8::try_from(i128::from(slot) - i128::from(site + 2)).map_err(|_| Never("the padding is out of reach"))?;
        let stub = crate::detour::near_code(slot as usize, stub_len, |at| stub_for(op, at as u64, next))
            .map_err(|e| match e {
                crate::detour::NotPlaced::Busy => Refusal::Later,
                crate::detour::NotPlaced::Unable => Never("no stub: no page of ours within reach, or a limit in RSP"),
            })? as u64;
        let on = i32::try_from(i128::from(stub) - i128::from(slot + 5)).map_err(|_| Never("the stub is out of reach"))?;
        let mut jump = [0xE9u8; 5];
        jump[1..].copy_from_slice(&on.to_le_bytes());
        // SAFETY: five bytes of padding that nothing runs (`padding_slot`),
        // made writable for the write and given their protection back.
        unsafe {
            let mut old = 0u32;
            if VirtualProtect(slot as *const _, 5, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err(Never("the padding could not be made writable"));
            }
            std::ptr::copy_nonoverlapping(jump.as_ptr(), slot as *mut u8, 5);
            VirtualProtect(slot as *const _, 5, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), slot as *const _, 5);
        }
        TAKEN.lock().unwrap_or_else(|e| e.into_inner()).push(slot);
        // Not full (checked above, and only this thread adds).
        PATCHED.add(site);
        // SAFETY: forwarded from the caller; the flag is held. The rest of
        // the instruction is left, and nothing resumes inside it.
        if !unsafe { short_jump(site, short) } {
            return Err(Never("its code could not be made writable"));
        }
        return Ok((stub, Via::Padding));
    }
    let following = window.get(at_site + len..at_site + len + 2).unwrap_or(&[]);
    let (lo, hi) = pun_window(site, len, following)
        .ok_or(Never("no int3 padding in a short jump's reach, and no jump fits over it"))?;
    if (site & 7) as usize + len > 8 {
        return Err(Never("no int3 padding in a short jump's reach, and its bytes are not in one aligned word"));
    }
    let stub = pun_code(lo, hi, stub_len, |at| stub_for(op, at, next))
        .ok_or(Never("no int3 padding in a short jump's reach, and the memory a jump over it reaches is taken"))?;
    let bytes = pun_bytes(site, len, following, stub).ok_or(Never("the stub is not where the jump over it reaches"))?;
    PATCHED.add(site);
    // SAFETY: forwarded from the caller; the flag is held. The bytes after
    // the instruction are as they were, so a thread resumed there (as the
    // handler resumes one) finds the next instruction whole.
    if !unsafe { write_code(site, &bytes) } {
        return Err(Never("its code could not be made writable"));
    }
    Ok((stub, Via::Punned))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The working set's answer for a resident page of this protection.
    fn page(protect: u32) -> usize {
        WS_VALID | (protect as usize) << WS_PROTECTION_SHIFT
    }

    const BASE: u64 = 0x1_4000_0000;

    #[test]
    fn a_writable_run_ends_at_the_first_page_that_is_not() {
        let answers = [page(0x04), page(0x04), page(0x40), page(0x02), page(0x04)];
        assert_eq!(resident_run(BASE, answers), Resident::Writable(BASE + 3 * PAGE));
    }

    #[test]
    fn a_run_ends_at_a_page_that_is_not_resident() {
        let answers = [page(0x04), 0, page(0x04)];
        assert_eq!(resident_run(BASE, answers), Resident::Writable(BASE + PAGE));
    }

    #[test]
    fn caching_modifiers_keep_a_page_writable_and_a_guard_does_not() {
        let answers = [page(0x04 | 0x200), page(0x04 | 0x400), page(0x04 | 0x100)];
        assert_eq!(resident_run(BASE, answers), Resident::Writable(BASE + 2 * PAGE));
        assert_eq!(resident_run(BASE, [page(0x04 | 0x100)]), Resident::Not);
    }

    #[test]
    fn a_resident_first_page_that_may_not_be_written_is_said_so() {
        // Read-only, as a block the layer guards is; execute-read; write-copy.
        for protect in [0x02, 0x20, 0x08, 0x01] {
            assert_eq!(resident_run(BASE, [page(protect), page(0x04)]), Resident::Not, "{protect:#x}");
        }
    }

    #[test]
    fn a_first_page_not_resident_is_left_to_virtual_query() {
        assert_eq!(resident_run(BASE, [0, page(0x04)]), Resident::Unknown);
        // Not resident with protection bits set: still not known.
        assert_eq!(resident_run(BASE, [page(0x04) & !WS_VALID]), Resident::Unknown);
        assert_eq!(resident_run(BASE, std::iter::empty()), Resident::Unknown);
    }

    /// A function of `code` in a fresh executable page of ours, never freed.
    #[cfg(windows)]
    fn code_page(code: &[u8]) -> usize {
        use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_EXECUTE_READWRITE as RWX, VirtualAlloc};
        // SAFETY: a fresh allocation of our own, which `code` fits.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, RWX) };
        assert!(!page.is_null());
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len()) };
        page as usize
    }

    #[cfg(windows)]
    #[test]
    fn the_working_set_answers_for_memory_of_this_process() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree};
        let size = 64 * PAGE as usize;
        // SAFETY: a fresh read-write allocation of our own, freed below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        assert!(!base.is_null());
        let at = base as u64;
        // Nothing touched yet: not resident.
        assert_eq!(resident(at, at + 8 * PAGE), Resident::Unknown);
        // SAFETY: the first 16 pages are ours, committed read-write.
        unsafe { std::ptr::write_bytes(base.cast::<u8>(), 1, 16 * PAGE as usize) };
        assert_eq!(resident(at, at + 64 * PAGE), Resident::Writable(at + 16 * PAGE));
        // A page made read-only, as the layer's guarded blocks are.
        let mut old = 0;
        // SAFETY: a page of the allocation above.
        assert_ne!(unsafe { VirtualProtect((at + 4 * PAGE) as *const _, PAGE as usize, PAGE_READONLY, &mut old) }, 0);
        assert_eq!(resident(at, at + 64 * PAGE), Resident::Writable(at + 4 * PAGE));
        assert_eq!(resident(at + 4 * PAGE, at + 64 * PAGE), Resident::Not);
        assert_eq!(writable_end(at + 4 * PAGE, at + 5 * PAGE), None);
        assert_eq!(resident_protection(at + 4 * PAGE), Some(PAGE_READONLY));
        assert!(protection_readable(PAGE_READONLY));
        // The span asked about stops at `want`, rounded up to its page.
        assert_eq!(resident(at + 8 * PAGE, at + 9 * PAGE + 1), Resident::Writable(at + 10 * PAGE));
        // SAFETY: frees the allocation made above.
        unsafe { VirtualFree(base, 0, MEM_RELEASE) };
    }

    /// What one `clzero` that faults costs, the handler's work included, and
    /// one given a jump to code of ours (`cargo test --release -p
    /// larp-loader --lib -- --ignored --nocapture`).
    #[cfg(windows)]
    #[test]
    #[ignore = "a timing, not a check"]
    fn time_a_faulting_clzero() {
        crate::crash::report_crashes();
        // mov rax, rcx; clzero; ret: at offset 6, where neither a short jump
        // nor a jump over it is one aligned word (it goes on faulting), and
        // with padding after it.
        let faulting = [0x90, 0x90, 0x90, 0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3];
        let mut padded = vec![0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3];
        padded.resize(16, 0xCC);
        padded.push(0x90);
        for (code, what) in [(&faulting[..], "faulting"), (&padded[..], "jumping")] {
            let page = code_page(code);
            // SAFETY: the code above, a leaf taking one pointer.
            let f: extern "system" fn(*mut u8) = unsafe { std::mem::transmute(page) };
            let mut buffer = vec![1u8; 0x2000];
            let line = (buffer.as_mut_ptr() as usize).next_multiple_of(64) as *mut u8;
            f(line);
            let n = 200_000u32;
            let began = std::time::Instant::now();
            for _ in 0..n {
                f(line);
            }
            let each = began.elapsed() / n;
            eprintln!("one {what} clzero: {each:?} ({:.0} per second on one thread)", 1.0 / each.as_secs_f64());
            // SAFETY: `line` is 64 bytes inside `buffer`.
            assert!(unsafe { std::slice::from_raw_parts(line, 64) }.iter().all(|&b| b == 0));
        }
        eprintln!("{}", summary());
    }

    /// Bytes from `from` for [`padding_slot`]: `nop`s, with `int3` over each
    /// run given (start and end, as offsets from `from`).
    fn window(runs: &[(usize, usize)]) -> Vec<u8> {
        let mut bytes = vec![0x90u8; (SHORT_BACK + SHORT_ON + 5) as usize];
        for &(start, end) in runs {
            bytes[start..end].fill(0xCC);
        }
        bytes
    }

    /// A site whose short jump reaches back to `FROM` exactly.
    const FROM: u64 = 0x1_4000_1000;
    const SITE: u64 = FROM + SHORT_BACK - 2;

    #[test]
    fn a_slot_is_padding_that_ends_where_a_function_may_begin() {
        let any = |_: u64| true;
        assert_eq!(padding_slot(SITE, FROM, &window(&[(40, 48)]), any, &[]), Some(FROM + 40));
        // Ends off a 16-byte boundary: not known to be padding.
        assert_eq!(padding_slot(SITE, FROM, &window(&[(40, 47)]), any, &[]), None);
        // Too short for the five bytes.
        assert_eq!(padding_slot(SITE, FROM, &window(&[(44, 48)]), any, &[]), None);
        // Cut by the window's end: where it ends is not known.
        let mut cut = window(&[]);
        let n = cut.len();
        cut[n - 6..].fill(0xCC);
        assert_eq!(padding_slot(SITE, FROM, &cut, any, &[]), None);
        // A run that begins before the window serves from its start.
        assert_eq!(padding_slot(SITE, FROM, &window(&[(0, 16)]), any, &[]), Some(FROM));
        // The first run that serves.
        assert_eq!(padding_slot(SITE, FROM, &window(&[(40, 47), (72, 80), (100, 112)]), any, &[]), Some(FROM + 72));
    }

    #[test]
    fn a_slot_is_in_reach_in_code_and_clear_of_slots_taken() {
        let any = |_: u64| true;
        // Five bytes taken where the run begins: the next five serve.
        let runs = window(&[(32, 48)]);
        assert_eq!(padding_slot(SITE, FROM, &runs, any, &[FROM + 32]), Some(FROM + 37));
        assert_eq!(padding_slot(SITE, FROM, &runs, any, &[FROM + 37]), Some(FROM + 32));
        // No five free bytes left in the run.
        assert_eq!(padding_slot(SITE, FROM, &runs, any, &[FROM + 35, FROM + 40]), None);
        assert_eq!(padding_slot(SITE, FROM, &window(&[(40, 48)]), any, &[FROM + 43]), None);
        // Not code: never.
        assert_eq!(padding_slot(SITE, FROM, &runs, |at| at < FROM + 36, &[]), None);
        // The farthest a short jump goes on: a slot at `site + 2 + 127`.
        let on = SHORT_BACK + SHORT_ON;
        let far = window(&[(on as usize, on as usize + 5)]);
        assert_eq!(padding_slot(SITE, FROM, &far, any, &[]), None, "run ends off a boundary");
        let at = (FROM + on).next_multiple_of(16);
        let reach = window(&[((at - FROM) as usize - 16, (at - FROM) as usize)]);
        let slot = padding_slot(SITE, FROM, &reach, any, &[]).expect("in reach");
        assert!((SITE + 2 - SHORT_BACK..=SITE + 2 + SHORT_ON).contains(&slot));
        // Window starting before reach: slots there are passed over.
        let early = window(&[(0, 16)]);
        assert_eq!(padding_slot(SITE + 8, FROM, &early, any, &[]), Some(FROM + 8));
    }

    #[cfg(windows)]
    #[test]
    fn a_set_of_sites_finds_what_it_holds_and_fills_up() {
        let set = Box::new(Sites::new());
        let sites: Vec<u64> = (1..=SITES as u64).map(|i| 0x1_4000_0000 + i * 0x40).collect();
        for &site in &sites {
            assert!(set.add(site));
        }
        assert!(set.full());
        assert!(!set.add(0x2_0000_0000));
        assert!(set.add(sites[7]), "already in it");
        assert!(sites.iter().all(|&s| set.contains(s)));
        assert!(!set.contains(0x2_0000_0000) && !set.contains(0x1_4000_0000));
        assert!(!set.add(0));
    }

    #[test]
    fn stubs_have_their_lengths_and_refuse_what_they_cannot_do() {
        assert_eq!(single_stub(0x1000, 0x2000, false).map(|s| s.len()), Some(SINGLE_STUB));
        assert_eq!(single_stub(0x1000, 0x2000, true).map(|s| s.len()), Some(SINGLE_STUB_32));
        for limit in [1, 2, 3, 5, 7, 8, 9, 15] {
            assert_eq!(loop_stub(0x1000, limit, 0x2000).map(|s| s.len()), Some(LOOP_STUB), "{limit}");
        }
        // RAX is the loop's own; RSP moves with the pushes.
        for limit in [0, 4, 16] {
            assert_eq!(loop_stub(0x1000, limit, 0x2000), None, "{limit}");
        }
        // Out of a 32-bit displacement's reach.
        assert_eq!(single_stub(0x1000, 0x1_0000_1000, false), None);
        assert_eq!(single_stub(0x1_0000_1000, 0x1000, false), None);
        // The jump back counts from the stub's end.
        let stub = single_stub(0x1000, 0x1000, false).unwrap();
        assert_eq!(stub[SINGLE_STUB - 5..], [0xE9, 0xE2, 0xFF, 0xFF, 0xFF]);
    }

    /// A function in a fresh page of ours: `prologue`, then a jump to the
    /// stub that `stub` makes for the address it will lie at (0x100), which
    /// jumps back to `back` (at 0x80).
    #[cfg(windows)]
    fn stub_function(prologue: &[u8], stub: impl FnOnce(u64, u64) -> Option<Vec<u8>>, back: &[u8]) -> usize {
        let page = code_page(&[0xCC; 0x200]);
        let (at, to) = (page as u64 + 0x100, page as u64 + 0x80);
        let start = jump_to(prologue.to_vec(), page as u64, at).unwrap();
        let stub = stub(at, to).unwrap();
        // SAFETY: the page is ours, read-write-execute, 0x200 bytes long.
        unsafe {
            std::ptr::copy_nonoverlapping(start.as_ptr(), page as *mut u8, start.len());
            std::ptr::copy_nonoverlapping(back.as_ptr(), to as *mut u8, back.len());
            std::ptr::copy_nonoverlapping(stub.as_ptr(), at as *mut u8, stub.len());
        }
        page
    }

    /// A buffer of ones, and a 64-byte-aligned address 256 bytes into it.
    fn ones() -> (Vec<u8>, usize) {
        let buffer = vec![1u8; 0x4000];
        let base = (buffer.as_ptr() as usize).next_multiple_of(64) + 256;
        (buffer, base)
    }

    /// Where `buffer`'s zeroes are, as offsets from `base`.
    fn zeroes(buffer: &[u8], base: usize) -> std::ops::Range<isize> {
        let start = buffer.as_ptr() as usize;
        let first = buffer.iter().position(|&b| b == 0).expect("something zeroed");
        let end = first + buffer[first..].iter().take_while(|&&b| b == 0).count();
        assert!(buffer[end..].iter().all(|&b| b == 1), "one run of zeroes");
        (start + first) as isize - base as isize..(start + end) as isize - base as isize
    }

    #[cfg(windows)]
    #[test]
    fn the_lone_clzero_stub_zeroes_one_line_and_keeps_every_register() {
        const RET: u8 = 0xC3;
        // mov rax, rcx; back: ret (RAX), or mov rax, rcx / mov rax, rdi first.
        for (addr32, back, keeps) in [
            (false, &[RET][..], "rax"),
            (true, &[RET][..], "rax"),
            (false, &[0x48, 0x89, 0xC8, RET][..], "rcx"),
            (false, &[0x48, 0x89, 0xF8, RET][..], "rdi"),
        ] {
            let page = stub_function(&[0x48, 0x89, 0xC8, 0x48, 0x89, 0xD7], |at, to| single_stub(at, to, addr32), back);
            // SAFETY: the function above: RCX the address, RDX a value for RDI.
            let f: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
            let (buffer, base) = ones();
            if addr32 && base >> 32 != 0 {
                continue;
            }
            let got = f(base + 70, 0x5151);
            let want = match keeps {
                "rax" | "rcx" => base + 70,
                _ => 0x5151,
            };
            assert_eq!(got, want, "{keeps}");
            assert_eq!(zeroes(&buffer, base), 64..128, "{keeps}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_loop_stub_zeroes_what_the_loop_would_and_leaves_rax_as_it_would() {
        // mov rax, rcx; mov r8, rdx: the limit in RDX, or in R8.
        let prologue = [0x48, 0x89, 0xC8, 0x4C, 0x8B, 0xC2];
        for limit in [2, 8] {
            let page = stub_function(&prologue, |at, to| loop_stub(at, limit, to), &[0xC3]);
            // SAFETY: the function above: RCX the start, RDX the limit.
            let f: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
            for (start, end, lines) in [(5, 5 + 641, 11), (0, 640, 10), (0, 641, 11), (200, 0, 1), (64, 64, 1)] {
                let (buffer, base) = ones();
                let got = f(base + start, base + end);
                assert_eq!(got, base + start + lines * 64, "limit {limit}: {start}..{end}");
                let first = start as isize & !63;
                assert_eq!(zeroes(&buffer, base), first..first + 64 * lines as isize, "limit {limit}: {start}..{end}");
            }
        }
        // The registers it borrows are given back (RCX, RDX, RDI).
        let back = [0x48, 0x01, 0xD1, 0x48, 0x01, 0xF9, 0x48, 0x89, 0xC8, 0xC3]; // add rcx, rdx; add rcx, rdi; mov rax, rcx
        let page = stub_function(&[0x48, 0x89, 0xC8, 0x48, 0x31, 0xFF], |at, to| loop_stub(at, 2, to), &back);
        // SAFETY: as above; RDI is cleared first (xor rdi, rdi).
        let f: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
        let (_buffer, base) = ones();
        assert_eq!(f(base, base + 128), base + base + 128);
    }

    /// Whether this processor does `clzero` itself (an AMD one), so that it
    /// never faults.
    fn clzero_native() -> bool {
        use std::arch::x86_64::__cpuid;
        __cpuid(0x8000_0000).eax >= 0x8000_0008 && __cpuid(0x8000_0008).ebx & 1 != 0
    }

    #[cfg(windows)]
    #[test]
    fn a_faulting_clzero_is_given_a_jump_and_faults_no_more() {
        crate::crash::report_crashes();
        let mut code = vec![0x90u8; 0x100];
        // 0x00: mov rax, rcx; clzero; add rax, 40h; cmp rax, rdx; jb 3; ret,
        // then padding to 0x20.
        code[..16].copy_from_slice(&[
            0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4, 0xC3,
        ]);
        code[16..32].fill(0xCC);
        // 0x40: mov rax, rcx; clzero; ret, then padding to 0x50.
        code[0x40..0x47].copy_from_slice(&[0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3]);
        code[0x47..0x50].fill(0xCC);
        let page = code_page(&code);
        // SAFETY: the two functions above.
        let zero_loop: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
        let lone: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(page + 0x40) };
        let byte = |offset: usize| unsafe { (page as *const u8).add(offset).read_volatile() };
        let native = clzero_native();
        let sites = [page as u64 + 3, page as u64 + 0x43];
        // Until each site has its jump (one meets another test's patching
        // and waits for its next fault).
        for _ in 0..50 {
            let (_buffer, base) = ones();
            zero_loop(base, base + 64);
            lone(base);
            if native || (byte(3), byte(0x43)) == (0xEB, 0xEB) {
                break;
            }
        }
        let counted = sites.map(|site| HOT.count(site));
        for round in 0..3 {
            let (buffer, base) = ones();
            assert_eq!(zero_loop(base + 5, base + 5 + 641), base + 5 + 11 * 64, "round {round}");
            assert_eq!(zeroes(&buffer, base), 0..11 * 64, "round {round}");
            let (buffer, base) = ones();
            assert_eq!(zero_loop(base + 200, base), base + 264, "round {round}");
            assert_eq!(zeroes(&buffer, base), 192..256, "round {round}");
            let (buffer, base) = ones();
            assert_eq!(lone(base + 70), base + 70, "round {round}");
            assert_eq!(zeroes(&buffer, base), 64..128, "round {round}");
            if native {
                continue;
            }
            // Each site faulted, was given its jump, and faults no more.
            assert!(counted.iter().all(|&n| n >= 1));
            assert_eq!(sites.map(|site| HOT.count(site)), counted, "round {round}");
            assert_eq!((byte(3), byte(0x43)), (0xEB, 0xEB), "round {round}");
            assert!(PATCHED.contains(page as u64 + 3) && PATCHED.contains(page as u64 + 0x43));
        }
        // The rest of each site, and the code around them, is as it was.
        assert_eq!(byte(5), 0xFC);
        assert_eq!(byte(6), 0x48);
        assert_eq!(byte(0x45), 0xFC);
    }

    #[test]
    fn a_punned_jump_keeps_the_bytes_after_the_instruction() {
        let site = 0x7FF6_1234_5670;
        // A 3-byte instruction before `add rax, 40h` (48 83 C0 40): the
        // displacement's last two bytes are 48 83, so the code it reaches is
        // 0x7CB8_0000 before the jump's end, give or take 64 KiB.
        let (lo, hi) = pun_window(site, 3, &[0x48, 0x83]).unwrap();
        assert_eq!(lo, site + 5 - 0x7CB8_0000);
        assert_eq!(hi, lo + 0xFFFF);
        let stub = lo + 0x1230;
        let bytes = pun_bytes(site, 3, &[0x48, 0x83], stub).unwrap();
        assert_eq!(bytes.len(), 3);
        assert_eq!(bytes[0], 0xE9);
        let mut jump = bytes.clone();
        jump.extend_from_slice(&[0x48, 0x83]);
        let displacement = i32::from_le_bytes(jump[1..5].try_into().unwrap());
        assert_eq!(site.wrapping_add_signed(5 + i64::from(displacement)), stub);
        assert_eq!(pun_bytes(site, 3, &[0x48, 0x83], hi + 1), None);
        assert_eq!(pun_bytes(site, 3, &[0x48, 0x83], lo - 1), None);
        // A 4-byte one keeps one byte: a 16 MiB window.
        let (lo, hi) = pun_window(site, 4, &[0xC3]).unwrap();
        assert_eq!((lo, hi), (site + 5 + 0xC300_0000 - (1 << 32), site + 5 + 0xC3FF_FFFF - (1 << 32)));
        // Ahead of the jump, too.
        let (lo, _) = pun_window(site, 3, &[0x00, 0x10]).unwrap();
        assert_eq!(lo, site + 5 + 0x1000_0000);
        // Other lengths, bytes missing, out of the address space.
        assert_eq!(pun_window(site, 2, &[1, 2, 3]), None);
        assert_eq!(pun_window(site, 5, &[]), None);
        assert_eq!(pun_window(site, 3, &[0x48]), None);
        assert_eq!(pun_window(0x1000, 3, &[0x48, 0x83]), None);
        assert_eq!(pun_window(0x7FFF_FFFE_0000, 3, &[0xFF, 0x7F]), None);
    }

    #[test]
    fn the_kind_names_follow_the_kinds() {
        let ops = [
            Op::Clzero { addr32: false },
            Op::ZeroLoop { limit: 2 },
            Op::Rdpru,
            Op::Rdpid { reg: 0 },
            Op::Monitorx,
            Op::Mwaitx,
            Op::Clwb { plain: true },
            Op::Extrq { dst: 0, field: Field::Register(1) },
            Op::Insertq { dst: 0, src: 1, field: Field::Register(1) },
            Op::Replaced,
        ];
        for op in ops {
            let (name, bit) = op.kind();
            assert_eq!(KIND_NAMES[bit.trailing_zeros() as usize], name);
        }
        assert_eq!(rdpru_stub(0x1000, 0x2000).map(|s| s.len()), Some(RDPRU_STUB));
        assert_eq!(stub_len(Op::Rdpru), Some(RDPRU_STUB));
        assert_eq!(stub_len(Op::Monitorx), None);
    }

    #[cfg(windows)]
    #[test]
    fn the_hot_table_counts_each_address() {
        let hot = Box::new(Hot::new());
        for _ in 0..5 {
            hot.note(0x1000, 2);
        }
        hot.note(0x2000, 1);
        assert_eq!((hot.count(0x1000), hot.count(0x2000), hot.count(0x3000)), (5, 1, 0));
        assert_eq!(hot.top(1), vec![(0x1000, 5, 2)]);
        // Many addresses: some find no slot, none is counted wrong.
        for site in 1..=4 * HOT_SLOTS as u64 {
            hot.note(site << 6, 0);
        }
        assert_eq!(hot.count(0x1000), 6);
        assert!(hot.top(HOT_SLOTS).len() <= HOT_SLOTS);
    }

    #[cfg(windows)]
    #[test]
    fn the_rdpru_stub_reads_the_time_stamp_counter_and_keeps_the_flags() {
        // back: shl rdx, 32; or rax, rdx; ret (EDX:EAX in RAX).
        let back = [0x48, 0xC1, 0xE2, 0x20, 0x48, 0x09, 0xD0, 0xC3];
        let page = stub_function(&[], rdpru_stub, &back);
        // SAFETY: the function above: ECX the register.
        let f: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(page) };
        // SAFETY: reads the time-stamp counter.
        let before = unsafe { core::arch::x86_64::_rdtsc() };
        let (mperf, aperf) = (f(0), f(1));
        let after = unsafe { core::arch::x86_64::_rdtsc() };
        assert!(before <= mperf && mperf <= aperf && aperf <= after, "{before} {mperf} {aperf} {after}");
        assert_eq!((f(2), f(u32::MAX)), (0, 0));
    }

    /// Reserves the 64 KiB block at `base`, where nothing is: what a punned
    /// jump reaches is then taken, and the site must be left to fault.
    #[cfg(windows)]
    fn take(base: u64) -> bool {
        // SAFETY: a reservation at an address of our choosing, or nothing.
        let got = unsafe { VirtualAlloc(base as *const _, PUN_BLOCK as usize, MEM_RESERVE, PAGE_READWRITE) };
        got as u64 == base
    }

    #[cfg(windows)]
    #[test]
    fn sites_with_no_padding_are_given_a_jump_over_the_instruction() {
        crate::crash::report_crashes();
        let mut code = vec![0x90u8; 0x100];
        // 0x0D: mov rax, rcx; 0x10: clzero; add rax, 40h; cmp rax, rdx; jb; ret.
        code[0x0D..0x1D].copy_from_slice(&[
            0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4, 0xC3,
        ]);
        // 0x40: mov rax, rcx; 0x43: clzero; ret; int3 (its jump reaches
        // other memory than the site below's).
        code[0x40..0x48].copy_from_slice(&[0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3, 0xCC]);
        // 0x80: rdpru; shl rdx, 32; or rax, rdx; ret.
        code[0x80..0x8B].copy_from_slice(&[0x0F, 0x01, 0xFD, 0x48, 0xC1, 0xE2, 0x20, 0x48, 0x09, 0xD0, 0xC3]);
        // 0xA0: mov rax, rcx; monitorx (in one aligned word: a `nop` in
        // place); mwaitx (across two: a jump over it); ret.
        code[0xA0..0xAA].copy_from_slice(&[0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFA, 0x0F, 0x01, 0xFB, 0xC3]);
        // 0xC6: mov rax, rcx; 0xC9: clzero; ret: where a jump over it reaches
        // is taken below.
        code[0xC6..0xCD].copy_from_slice(&[0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFC, 0xC3]);
        // 0xE4: mov rax, rcx; 0xE7: monitorx; 0xEF: mwaitx; ret: each begins in
        // the last byte of an aligned word, so a `nop` by its last two bytes.
        code[0xE4..0xF3].copy_from_slice(&[
            0x48, 0x89, 0xC8, 0x0F, 0x01, 0xFA, 0x90, 0x90, 0x90, 0x90, 0x90, 0x0F, 0x01, 0xFB, 0xC3,
        ]);
        let page = code_page(&code);
        let at = |offset: usize| page as u64 + offset as u64;
        let (lo, _) = pun_window(at(0xC9), 3, &[0xC3, 0x90]).unwrap();
        let blocked = take(lo & !(PUN_BLOCK - 1)) && take((lo & !(PUN_BLOCK - 1)) + PUN_BLOCK);
        eprintln!("the memory a jump over the site at {:#x} reaches taken: {blocked}", at(0xC9));
        // SAFETY: the functions above.
        let zero_loop: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page + 0x0D) };
        let lone: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(page + 0x40) };
        let rdpru: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(page + 0x80) };
        let wait: extern "system" fn(usize, u32, u32) -> usize = unsafe { std::mem::transmute(page + 0xA0) };
        let refused: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(page + 0xC6) };
        let wait_late: extern "system" fn(usize, u32, u32) -> usize = unsafe { std::mem::transmute(page + 0xE4) };
        let byte = |offset: usize| unsafe { (page as *const u8).add(offset).read_volatile() };
        let native = clzero_native();
        let sites = [0x10, 0x43, 0x80, 0xA3, 0xA6, 0xE7, 0xEF].map(at);
        let done = || {
            (byte(0x10), byte(0x43), byte(0x80), byte(0xA3), byte(0xA6), byte(0xE8), byte(0xF0))
                == (0xE9, 0xE9, 0xE9, 0x0F, 0xEB, 0x1F, 0x1F)
        };
        // Until each site has its jump (one meets another test's patching
        // and waits for its next fault).
        for _ in 0..50 {
            let (_buffer, base) = ones();
            zero_loop(base, base + 64);
            lone(base);
            refused(base);
            rdpru(0);
            wait(0, 0, 0);
            wait_late(0, 0, 0);
            if native || done() {
                break;
            }
        }
        let counted = sites.map(|site| HOT.count(site));
        let refusals = HOT.count(at(0xC9));
        let mut last = 0;
        for round in 0..3 {
            let (buffer, base) = ones();
            assert_eq!(zero_loop(base + 5, base + 5 + 641), base + 5 + 11 * 64, "round {round}");
            assert_eq!(zeroes(&buffer, base), 0..11 * 64, "round {round}");
            let (buffer, base) = ones();
            assert_eq!(lone(base + 70), base + 70, "round {round}");
            assert_eq!(zeroes(&buffer, base), 64..128, "round {round}");
            let (buffer, base) = ones();
            assert_eq!(refused(base + 70), base + 70, "round {round}");
            assert_eq!(zeroes(&buffer, base), 64..128, "round {round}");
            let now = rdpru(0);
            assert!(now > last, "round {round}: {now} after {last}");
            last = now;
            assert_eq!(rdpru(7), 0, "round {round}");
            assert_eq!(wait(0x1234, 0, 0), 0x1234, "round {round}");
            assert_eq!(wait_late(0x5678, 0, 0), 0x5678, "round {round}");
            if native {
                continue;
            }
            // Each site faulted, was given its jump (or replaced), and faults
            // no more.
            assert!(counted.iter().all(|&n| n >= 1));
            assert_eq!(sites.map(|site| HOT.count(site)), counted, "round {round}");
            assert_eq!((byte(0x10), byte(0x43), byte(0x80)), (0xE9, 0xE9, 0xE9), "round {round}");
            assert_eq!((byte(0xA3), byte(0xA4), byte(0xA5)), (0x0F, 0x1F, 0x00), "round {round}");
            // The `mwaitx` at 0xA6 spans two aligned words: a short jump over
            // it instead.
            assert_eq!((byte(0xA6), byte(0xA7), byte(0xA8)), (0xEB, 0x01, 0xFB), "round {round}");
            // Those at 0xE7 and 0xEF begin in a word's last byte: a `nop`,
            // its first byte (0F) as it was.
            assert_eq!((byte(0xE7), byte(0xE8), byte(0xE9)), (0x0F, 0x1F, 0x00), "round {round}");
            assert_eq!((byte(0xEF), byte(0xF0), byte(0xF1)), (0x0F, 0x1F, 0x00), "round {round}");
            assert_eq!(byte(0xF2), 0xC3, "round {round}");
            // The bytes after each instruction are as they were.
            assert_eq!((byte(0x13), byte(0x14), byte(0x15)), (0x48, 0x83, 0xC0), "round {round}");
            assert_eq!((byte(0x46), byte(0x83), byte(0x84)), (0xC3, 0x48, 0xC1), "round {round}");
            if blocked {
                // No room: it goes on faulting, and is said so once.
                assert_eq!(byte(0xC9), 0x0F, "round {round}");
                assert_eq!(HOT.count(at(0xC9)), refusals + round as u64 + 1, "round {round}");
                assert!(REFUSED.contains(at(0xC9)));
            }
        }
    }
}
