//! The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one: the
//! linker takes this function and not the one of the system's library.

use std::iter;

use libc::{c_char, c_int, utsname};
use sentry::protocol::{DebugImage, Event};

#[unsafe(no_mangle)]
extern "C" fn uname(machine: &mut utsname) -> c_int {
    set(&mut machine.sysname, "Linux");
    set(&mut machine.nodename, "shop");
    set(&mut machine.release, "6.12.0");
    set(&mut machine.version, "#1 SMP");
    set(&mut machine.machine, "x86_64");
    0
}

fn set(field: &mut [c_char], text: &str) {
    for (to, from) in field.iter_mut().zip(text.bytes().chain(iter::repeat(0))) {
        *to = from as c_char;
    }
}

/// The SDK also lists what is loaded into the process. One of it is a part of the kernel, with an id that
/// tells which.
pub fn without_kernel(mut event: Event<'static>) -> Option<Event<'static>> {
    let images = &mut event.debug_meta.to_mut().images;
    images.retain(|image| match image {
        DebugImage::Symbolic(image) => !image.name.starts_with("linux-vdso"),
        _ => true,
    });
    Some(event)
}
