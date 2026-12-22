//! The redirected call: what the CarPlay library runs instead of its signing function.

use core::arch::global_asm;
use core::ffi::{CStr, c_int, c_void};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::challenge::{self, PublicKey, VERSIONS};
use crate::libc::{self, File};
use crate::library::{self, FILE_SIZE, SIGN_CALL, SIGN_CALL_PAGE, SIGNER};

/// Where the emulation has the authentication chip (`nac_mfi::board`).
const CHIP_BUS: &CStr = c"/dev/i2c-3";
const CHIP_ADDRESS: u8 = 0x10;

/// The library's signing function: `(digest, length, &signature, &signature_length, auth)`.
type Signer = unsafe extern "C" fn(*const u8, usize, *mut *mut u8, *mut u32, *mut c_void) -> c_int;

/// The address of the library's [`Signer`], set before the call is redirected.
static SIGNER_ADDRESS: AtomicUsize = AtomicUsize::new(0);

// Runs in place of the library's signing function, with the caller's registers and stack frame as
// they are at that call: does what the two other replaced instructions did (the fourth argument,
// and the fifth, from r9), and adds the two public keys: the unit's, whose address the caller has
// in its frame, and the phone's, in r8.
global_asm!(
    ".pushsection .text.carplay_hash_sign_call, \"ax\", %progbits",
    ".arm",
    ".p2align 2",
    ".hidden carplay_hash_sign_call",
    ".globl carplay_hash_sign_call",
    ".type carplay_hash_sign_call, %function",
    "carplay_hash_sign_call:",
    "add r3, r7, #8",
    "ldr ip, [sp, #0x24]",
    "push {{r4, lr}}",
    "sub sp, sp, #16",
    "str r9, [sp]",
    "str ip, [sp, #4]",
    "str r8, [sp, #8]",
    "bl {sign}",
    "add sp, sp, #16",
    "pop {{r4, pc}}",
    ".size carplay_hash_sign_call, . - carplay_hash_sign_call",
    ".popsection",
    sign = sym sign,
);

unsafe extern "C" {
    fn carplay_hash_sign_call();
}

/// Has the digest of the two public keys signed: SHA-256 if the chip is of the newer generation,
/// otherwise the library's own `digest`.
///
/// # Safety
///
/// Called by `carplay_hash_sign_call` only: the first five arguments are those of the library's
/// call, and the keys are valid.
unsafe extern "C" fn sign(
    digest: *const u8,
    length: usize,
    signature: *mut *mut u8,
    signature_length: *mut u32,
    auth: *mut c_void,
    unit: &PublicKey,
    phone: &PublicKey,
) -> c_int {
    // SAFETY: set to the library's signing function before the first call comes here.
    let signer: Signer = unsafe { core::mem::transmute(SIGNER_ADDRESS.load(Ordering::Acquire)) };
    let versions = chip_versions();
    if versions.is_none() {
        libc::log(c"the chip's version can't be read: it signs the library's own digest");
    }
    if !versions.is_some_and(challenge::signs_sha256) {
        // SAFETY: the library's own call.
        return unsafe { signer(digest, length, signature, signature_length, auth) };
    }
    libc::log(c"the chip signs a SHA-256 digest");
    let digest = challenge::digest(unit, phone);
    // SAFETY: the library's own call but for the digest, which is only read until it returns.
    unsafe { signer(digest.as_ptr(), digest.len(), signature, signature_length, auth) }
}

/// The chip's version registers, or nothing if no chip answers.
///
/// `ipod-player` uses the same chip and selects a register in one transfer and reads it in the
/// next: a selection of ours in between would make it read the versions instead. By now it should be
/// done with that (inferred): the phone has accepted the unit's certificate, and asks for the
/// signature this is for only afterwards.
fn chip_versions() -> Option<[u8; VERSIONS]> {
    let chip = File::i2c_device(CHIP_BUS, CHIP_ADDRESS)?;
    let mut versions = [0; VERSIONS];
    // A chip doesn't acknowledge while it is busy.
    for _ in 0..5 {
        if chip.write(&[0]) && chip.read_exact(&mut versions) {
            return Some(versions);
        }
        libc::sleep_ms(10);
    }
    None
}

/// Redirects the call in the library loaded at `base` from `path`, if it is the one we know, and
/// logs the outcome.
///
/// # Safety
///
/// `path` has been loaded, its `NmeCreateCinemoCarPlay` is at `base + CREATE`, and no CarPlay
/// session has started.
pub unsafe fn install(path: &CStr, base: usize) {
    let known = libc::read_file(path, FILE_SIZE + 1).filter(|file| library::is_known(file));
    let Some(file) = known else {
        libc::log(c"not the CarPlay library this was made for: left as it is");
        return;
    };
    let pages = base + SIGN_CALL_PAGE.start..base + SIGN_CALL_PAGE.end;
    // SAFETY: the known file has code there, which is loaded and readable.
    let loaded = unsafe { core::slice::from_raw_parts(pages.start as *const u8, pages.len()) };
    if loaded != &file[SIGN_CALL_PAGE] {
        libc::log(c"the CarPlay library is not loaded as expected: left as it is");
        return;
    }
    SIGNER_ADDRESS.store(base + SIGNER, Ordering::Release);
    let call = library::call(carplay_hash_sign_call as *const () as u32);
    // SAFETY: the page is code of the known library, and only a session runs these instructions.
    let replaced = unsafe { libc::replace_code(pages, (base + SIGN_CALL) as *mut u32, call) };
    libc::log(if replaced {
        c"CarPlay signs SHA-256 digests with a chip of the newer generation"
    } else {
        c"the CarPlay library can't be changed in memory: left as it is"
    });
}
