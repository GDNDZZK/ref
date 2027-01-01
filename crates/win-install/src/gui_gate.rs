use std::io;
use std::panic::catch_unwind;
use std::sync::OnceLock;

use crate::{RunGuard, enter_product};

const BLOCKED: i32 = 0;
const PORTABLE: i32 = 1;
const MANAGED: i32 = 2;

// SAFETY: This is the sole definition of the versioned symbol in gui/src/app/install_gate.h.
#[unsafe(no_mangle)]
pub extern "C" fn ref_win_enter_product_v1() -> i32 {
    // Statics are not dropped. Windows releases the shared lock at process exit.
    static START: OnceLock<io::Result<Option<RunGuard>>> = OnceLock::new();
    let result = START.get_or_init(|| {
        catch_unwind(|| std::env::current_exe().and_then(|exe| enter_product(&exe)))
            .unwrap_or_else(|_| Err(io::Error::other("Windows startup guard panicked")))
    });
    match result {
        Err(error) => {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("ref: Windows startup guard blocked launch: {error}\n"),
            );
            BLOCKED
        }
        Ok(None) => PORTABLE,
        Ok(Some(_)) => MANAGED,
    }
}
