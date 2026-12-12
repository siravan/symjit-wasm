//! The compiler (its C interface, re-exported) plus `sliced_defuns`: a `Defuns` holding two
//! Rust closures, `f(a, b, c) = a b + c` and `g(a) = a² + 1` (complex: `a² + 1 - i`), for
//! `SymjitCompiler.translate(.., functions = handle)`; released by `finalize_defuns`.

use num_complex::Complex;
use symjit_wasm::Defuns;

pub use symjit_wasm::*;

#[no_mangle]
pub extern "C" fn sliced_defuns(complex: bool) -> *mut Defuns {
    let mut df = Defuns::new();
    if complex {
        type C = Complex<f64>;
        df.add_sliced_func("f", Box::new(|a: &[C]| a[0] * a[1] + a[2]))
            .unwrap();
        df.add_sliced_func("g", Box::new(|a: &[C]| a[0] * a[0] + C::new(1.0, -1.0)))
            .unwrap();
    } else {
        df.add_sliced_func("f", Box::new(|a: &[f64]| a[0] * a[1] + a[2]))
            .unwrap();
        df.add_sliced_func("g", Box::new(|a: &[f64]| a[0] * a[0] + 1.0))
            .unwrap();
    }
    Box::into_raw(Box::new(df))
}
