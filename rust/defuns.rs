use anyhow::{anyhow, Result};
use num_complex::Complex;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::slice::from_raw_parts;
use std::sync::Arc;

use super::applet::Applet;
use super::code::Func;
use super::types::{ElemType, Element};

/// A sliced function: a closure of the arguments, as in symjit.
pub type ExternalFunction<T> = Box<dyn Fn(&[T]) -> T + Send + Sync>;

/// The closure of a sliced function, freed when the last `Defuns` holding it is dropped.
#[derive(Debug)]
pub struct RawBox {
    func_ptr: *mut c_void,
    elem_type: ElemType,
}

unsafe impl Send for RawBox {}
unsafe impl Sync for RawBox {}

impl Drop for RawBox {
    fn drop(&mut self) {
        unsafe {
            match self.elem_type {
                ElemType::RealF64(_) => {
                    drop(Box::from_raw(self.func_ptr as *mut ExternalFunction<f64>));
                }
                ElemType::ComplexF64(_) => {
                    drop(Box::from_raw(
                        self.func_ptr as *mut ExternalFunction<Complex<f64>>,
                    ));
                }
            }
        }
    }
}

/// symjit's `trampoline_homogenous`: calls the closure at `env` with `slice_len` arguments at
/// `slice_ptr` and writes the result to `res`. The interpreter and the modules call it (a
/// module through the compiler's function table, `docs/WASM.md`).
pub unsafe extern "C" fn trampoline_homogenous<T>(
    env: *const c_void,
    slice_ptr: *const T,
    slice_len: usize,
    res: *mut T,
) -> bool
where
    T: Sized + Copy + Default,
{
    let closure = &*(env as *const ExternalFunction<T>);
    let slice = from_raw_parts(slice_ptr, slice_len);
    *res = closure(slice);
    false
}

/// User-defined functions of a model:
///
/// * declared functions (`add_func`, `add_unary_complex`, ...): their name and number of
///   arguments; the module imports them from the `symjit` import module, beside the math
///   functions, and the host supplies them when it instantiates the module (see
///   `docs/WASM.md`). The bytecode interpreter cannot call them (it returns NaN).
/// * sliced functions (`add_sliced_func`): Rust closures of any number of arguments, as in
///   symjit. The interpreter calls them; a module calls them through the compiler's own
///   memory and function table, so only when the compiler runs as WebAssembly (wasm32) and
///   the module runs beside it, linked by `js/symjit.mjs` (`docs/WASM.md`).
///
/// * applets (`add_applet`): other compiled models of one output (`Application::seal`), as in
///   symjit. The module calls them as functions of its own (their code is linked in); the
///   interpreter runs their MIR.
///
/// `add_self` declares the name by which a model calls itself (recursion).
#[derive(Clone, Default)]
pub struct Defuns {
    pub funcs: HashMap<String, Func>,
    pub boxes: Vec<Arc<RawBox>>,
}

impl fmt::Debug for Defuns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&String> = self.funcs.keys().collect();
        names.sort();
        write!(f, "Defuns{:?}", names)
    }
}

impl Defuns {
    pub fn new() -> Defuns {
        Defuns {
            funcs: HashMap::new(),
            boxes: Vec::new(),
        }
    }

    fn declare(&mut self, name: &str, num_args: usize, complex: bool) -> Result<()> {
        if !(1..=2).contains(&num_args) {
            return Err(anyhow!(
                "`{}`: only unary and binary functions are supported",
                name
            ));
        }
        let key = if complex {
            format!("cplx_{}", name)
        } else {
            name.to_string()
        };
        // a user function shadows a built-in function of the same name, but an operator
        // (`abs`, `floor`, `min`, ...) is compiled inline and cannot be redefined
        if super::config::is_operator_name(name) {
            return Err(anyhow!(
                "`{}` is an operator of symjit and cannot be redefined by a user function",
                name
            ));
        }
        self.funcs.insert(key, Func::Import { num_args, complex });
        Ok(())
    }

    /// Declares a real function `name` of `num_args` (1 or 2) arguments. The module imports
    /// it as `symjit.<name>`: `(param f64 [f64]) (result f64)`.
    pub fn add_func(&mut self, name: &str, num_args: usize) -> Result<()> {
        self.declare(name, num_args, false)
    }

    pub fn add_unary(&mut self, name: &str) -> Result<()> {
        self.declare(name, 1, false)
    }

    pub fn add_binary(&mut self, name: &str) -> Result<()> {
        self.declare(name, 2, false)
    }

    /// Declares a complex function `name` of `num_args` (1 or 2) complex arguments, for
    /// complex models. The module imports it as `symjit.cplx_<name>`:
    /// `(param f64 f64 [f64 f64]) (result f64 f64)`, (re, im) pairs.
    pub fn add_func_complex(&mut self, name: &str, num_args: usize) -> Result<()> {
        self.declare(name, num_args, true)
    }

    pub fn add_unary_complex(&mut self, name: &str) -> Result<()> {
        self.declare(name, 1, true)
    }

    pub fn add_binary_complex(&mut self, name: &str) -> Result<()> {
        self.declare(name, 2, true)
    }

    /// Adds a sliced function `name`: a closure of its arguments (`f64` for real models,
    /// `Complex<f64>` for complex ones), called with as many as the model passes (up to
    /// `SLICE_CAP`), as symjit's `add_sliced_func`. A user function cannot have the name of one
    /// of symjit's functions or operators here (symjit 2.29.5's shadowing is not ported).
    pub fn add_sliced_func<T>(&mut self, name: &str, closure: ExternalFunction<T>) -> Result<()>
    where
        T: Copy + Sized + Element,
    {
        // a user function shadows a built-in function of the same name, but an operator
        // (`abs`, `floor`, `min`, ...) is compiled inline and cannot be redefined
        if super::config::is_operator_name(name) {
            return Err(anyhow!(
                "`{}` is an operator of symjit and cannot be redefined by a user function",
                name
            ));
        }

        let ext = Box::new(closure);
        let func_ptr = Box::into_raw(ext);
        let env = func_ptr as *const c_void;
        let f_scalar = trampoline_homogenous::<T> as *const c_void;

        self.funcs
            .insert(name.to_string(), Func::Slice { f_scalar, env });
        self.boxes.push(Arc::new(RawBox {
            func_ptr: func_ptr as *mut c_void,
            elem_type: T::get_type(T::default()),
        }));
        Ok(())
    }

    /// Defines `name` as another compiled model (`Application::seal`), as symjit's `add_applet`.
    /// Its arguments are its parameters (it has no states) and its one output (re, im if
    /// complex) is the result; the calling model must be real or complex as it is. Checked
    /// when a model calling it is compiled.
    pub fn add_applet(&mut self, name: &str, app: Applet) {
        self.funcs
            .insert(name.to_string(), Func::App(Box::new(app)));
    }

    /// Declares `name` as the model itself: calling it is a recursive call.
    pub fn add_self(&mut self, name: &str) {
        self.funcs.insert(name.to_string(), Func::Recursive);
    }

    pub fn len(&self) -> usize {
        self.funcs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
