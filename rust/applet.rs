use anyhow::{anyhow, Result};
use std::sync::Arc;

use super::config::Config;
use super::mir::Mir;
use super::runnable::Application;
use super::wasm::WasmCode;

/// A compiled model reduced to what a host needs to run it: the WebAssembly module and the
/// shape of its calls (see `docs/WASM.md`). `Application::seal` makes one.
///
/// An applet can also be called by other models (`Defuns::add_applet`, as in symjit): it keeps
/// its code as a function, which the module of a calling model links in, and its MIR, which
/// the interpreter runs.
#[derive(Clone)]
pub struct Applet {
    pub wasm: Vec<u8>,
    pub config: Config,
    pub count_states: usize,
    pub count_obs: usize,
    pub count_params: usize,
    pub count_diffs: usize,
    /// f64 values of the model memory of a direct call (states, observables, diffs)
    pub mem_size: usize,
    /// the module exports `fast` (one point per call, the states as arguments)
    pub has_fast: bool,
    /// `run` as a function a calling module includes (its applets with it)
    pub(crate) code: Arc<WasmCode>,
    /// the (real) MIR the module was compiled from, and the size of its stack frame in f64
    /// values, for the interpreter
    pub(crate) mir: Arc<Mir>,
    pub(crate) stack_len: usize,
}

impl Applet {
    pub fn new(app: Application) -> Result<Applet> {
        let has_fast = app.has_fast();
        let mem_size = app.prog.mem_size();
        let wasm = app
            .wasm
            .ok_or_else(|| anyhow!("a bytecode application has no WebAssembly module"))?;
        let code = app
            .code
            .ok_or_else(|| anyhow!("a bytecode application has no WebAssembly module"))?;
        let mir = Arc::new((*app.bytecode.mir).clone());
        let stack_len = app.bytecode.stack.len();
        Ok(Applet {
            wasm,
            config: app.config,
            count_states: app.count_states,
            count_obs: app.count_obs,
            count_params: app.count_params,
            count_diffs: app.count_diffs,
            mem_size,
            has_fast,
            code,
            mir,
            stack_len,
        })
    }

    /// The WebAssembly module.
    pub fn wasm(&self) -> &[u8] {
        &self.wasm
    }

    /// Whether a model of configuration `caller` can call this applet: the same kind of
    /// numbers (real or complex), one output, no states (its arguments are its parameters),
    /// and a model memory that fits the caller's spill area, where a direct call writes it.
    pub(crate) fn check_call(&self, name: &str, caller: &Config) -> Result<()> {
        let complex = self.config.is_complex();
        if complex != caller.is_complex() {
            return Err(anyhow!(
                "the applet `{}` is {}, whereas the model calling it is {}",
                name,
                if complex { "complex" } else { "real" },
                if complex { "real" } else { "complex" }
            ));
        }
        if self.count_obs != if complex { 2 } else { 1 } {
            return Err(anyhow!("the applet `{}` should have only one output", name));
        }
        if self.count_states != 0 {
            return Err(anyhow!(
                "the applet `{}` has states: an applet's arguments are its parameters",
                name
            ));
        }
        if self.mem_size > super::config::SPILL_AREA {
            return Err(anyhow!(
                "the applet `{}` has a model memory of {} values (at most {})",
                name,
                self.mem_size,
                super::config::SPILL_AREA
            ));
        }
        Ok(())
    }
}
