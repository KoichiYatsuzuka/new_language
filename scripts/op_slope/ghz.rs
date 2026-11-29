// ghz.rs — effective clock (GHz) from a chain of dependent adds (one cycle each), to turn ns into cycles (scripts/op_slope.ps1).
use std::arch::asm;
use std::hint::black_box;
use std::time::Instant;
fn main() {
    let n: u64 = black_box(500_000_000);
    for _ in 0..3 {
        let t = Instant::now();
        let mut x: u64 = black_box(1);
        for _ in 0..n {
            unsafe {
                asm!(
                    "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                    "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                    "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                    "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                    x = inout(reg) x, options(nomem, nostack)
                );
            }
        }
        let s = t.elapsed().as_secs_f64();
        println!("GHz ~ {:.3} (x={})", (n as f64 * 16.0) / s / 1e9, black_box(x) & 1);
    }
}
