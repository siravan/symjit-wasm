use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::Arc;

use super::applet::Applet;
use super::complexify::Complexifier;
use super::mir as mir_mod;
use super::config::Config;
use super::generator::Generator;
use super::mir::{CompiledMir, Mir};
use super::model::Program;
use super::symbol::Loc;
use super::utils::*;
use super::wasm::{custom_section, WasmCode, WasmGenerator, SHAPE_SECTION};

#[derive(Debug, PartialEq, Copy, Clone)]
pub enum CompilerType {
    /// a WebAssembly module (default; symjit's native types, e.g. `native`, map to it)
    Wasm,
    /// no module: the bytecode interpreter only (`Application::interpret`)
    ByteCode,
}

pub struct Application {
    pub prog: Program,
    pub config: Config,
    /// the WebAssembly module (None for `ty = "bytecode"`)
    pub wasm: Option<Vec<u8>>,
    /// `run` before the module is assembled, for the modules of models that call this one
    /// (`seal`, `Defuns::add_applet`); None for `ty = "bytecode"`
    pub(crate) code: Option<Arc<WasmCode>>,
    pub bytecode: CompiledMir,
    pub reals: HashSet<Loc>,
    /// the MIR before `Complexifier` (complex models), saved in `.sjb` files
    pub original: Option<Mir>,
    /// Set by `complexify`: `save` writes the complexified MIR instead of `original`.
    pub save_complexified: bool,
    pub params: Vec<f64>,
    pub first_state: usize,
    pub first_param: usize,
    pub first_obs: usize,
    pub first_diff: usize,
    pub count_states: usize,
    pub count_params: usize,
    pub count_obs: usize,
    pub count_diffs: usize,
}

impl Application {
    pub fn new(prog: Program, reals: HashSet<Loc>) -> Result<Application> {
        let mut mir = Mir::new(prog.config().clone());
        let mut prog = prog;
        prog.builder.compile_mir(&mut mir)?;
        prog.builder.optimize_mir(&mut mir)?;
        Self::with_mir(prog, reals, mir)
    }

    pub fn with_mir(mut prog: Program, reals: HashSet<Loc>, mut mir: Mir) -> Result<Application> {
        let first_state = 0;
        let first_param = 0;
        let first_obs = first_state + prog.count_states;
        let first_diff = first_obs + prog.count_obs;

        let count_states = prog.count_states;
        let count_params = prog.count_params;
        let count_obs = prog.count_obs;
        let count_diffs = prog.count_diffs;

        let params = vec![0.0; count_params + 1];

        let config = prog.config().clone();
        let mut original: Option<Mir> = None;

        // the module and the interpreter run real MIR: complex operations are lowered
        if config.is_complex() {
            original = Some(mir.clone());
            let complexified = Complexifier::new(&reals, config.clone()).complexify(&mir)?;

            // stable_math appends its constants (`mir.consts` starts as a copy of these)
            if complexified.consts.len() > prog.builder.consts.len() {
                prog.builder.consts = complexified.consts.clone();
            }

            mir = complexified;
        }

        let (wasm, code) = if config.is_wasm() {
            let (wasm, code) = Self::compile_wasm(&mir, &mut prog)?;
            (Some(wasm), Some(code))
        } else {
            (None, None)
        };

        // bytecode takes the ownership of mir
        let bytecode = Self::compile_bytecode(mir, &mut prog)?;

        Ok(Application {
            prog,
            config,
            wasm,
            code,
            bytecode,
            reals,
            original,
            save_complexified: false,
            params,
            first_state,
            first_param,
            first_obs,
            first_diff,
            count_states,
            count_params,
            count_obs,
            count_diffs,
        })
    }

    /// A light, self-contained form of the application: its module and call shape.
    pub fn seal(self) -> Result<Applet> {
        Applet::new(self)
    }

    /// The WebAssembly module (see `docs/WASM.md` for its interface); None for
    /// `ty = "bytecode"`.
    pub fn wasm(&self) -> Option<&[u8]> {
        self.wasm.as_deref()
    }

    /// Makes `save` write the complexified MIR (and sets `fast_complex = false`). A saved
    /// complexified application cannot be loaded back (`load` refuses it); it is for readers
    /// of the MIR. `original` keeps the MIR before complexification (`dump(.., "json")`).
    pub fn complexify(&mut self) -> Result<()> {
        if self.config.is_complex() {
            self.config.set_fast_complex(false);
            self.save_complexified = true;
        }
        Ok(())
    }

    /// Whether the module exports `fast`: one point per call, the states as arguments and
    /// the one observable as the result.
    pub fn has_fast(&self) -> bool {
        self.count_params == 0 && self.count_obs == 1 && self.count_diffs == 0
    }

    fn compile_wasm(mir: &Mir, prog: &mut Program) -> Result<(Vec<u8>, Arc<WasmCode>)> {
        let mut generator = WasmGenerator::new(prog.config().clone());
        generator.set_mem_size(prog.mem_size());
        if prog.count_params == 0 && prog.count_obs == 1 && prog.count_diffs == 0 {
            generator.export_fast(prog.mem_size());
        }
        prog.builder.compile_from_mir(
            mir,
            &mut generator,
            prog.count_states,
            prog.count_obs,
            prog.count_params,
        )?;
        generator.check()?;
        // the imports the host must supply: the user's functions, also those named like a
        // math function (they shadow it), the applets' included
        let user = generator.user_imports();
        let code = generator
            .code()
            .ok_or_else(|| anyhow!("the WebAssembly module was not built"))?;
        let mut module = generator.bytes();
        let shape = Self::shape(prog, &user);
        custom_section(&mut module, SHAPE_SECTION, shape.as_bytes());
        Ok((module, code))
    }

    /// The shape of the module's calls, as JSON (its custom section `symjit`): the counts of
    /// states, observables, parameters and diffs, in f64 values (a complex value is two), the
    /// size of the model memory in f64 values (states, then observables, then diffs),
    /// whether the model is complex, whether the module exports `fast`, and the imports that
    /// are the user's functions (`user`: the host must supply them, also those named like a
    /// math function). A Symbolica or `Composer` model has no states: its inputs are its
    /// parameters.
    fn shape(prog: &Program, user: &[String]) -> String {
        format!(
            "{{\"version\":1,\"states\":{},\"obs\":{},\"params\":{},\"diffs\":{},\"mem\":{},\
             \"complex\":{},\"fast\":{},\"user\":{}}}",
            prog.count_states,
            prog.count_obs,
            prog.count_params,
            prog.count_diffs,
            prog.mem_size(),
            prog.config().is_complex(),
            prog.count_params == 0 && prog.count_obs == 1 && prog.count_diffs == 0,
            serde_json::to_string(user).unwrap_or_else(|_| "[]".into())
        )
    }

    fn compile_bytecode(mir: Mir, prog: &mut Program) -> Result<CompiledMir> {
        let mem: Vec<f64> = vec![0.0; prog.mem_size()];
        // every slot `Mir::validate` allows (the spill area and `__Arg` slots, `Config::fixed`,
        // even if the program counts fewer)
        let size = prog
            .builder
            .stack_size()
            .max(prog.config().fixed() as usize);
        let stack: Vec<f64> = vec![0.0; size];

        Ok(CompiledMir::new(mir, mem, stack))
    }

    /// this application as JSON (mir/json.rs) with `mir` as its MIR, in the file `name`
    fn save_mir_json(&self, name: &str, mir: &Mir) -> bool {
        let text = mir_mod::json::application_to_json(
            &self.prog,
            0,
            mir,
            &self.reals,
            Self::PRODUCER,
            &Self::call_table(&self.prog),
        )
        .and_then(|value| Ok(serde_json::to_string(&value)?));
        match text {
            Ok(text) => std::fs::write(name, text).is_ok(),
            Err(_) => false,
        }
    }

    /// Writes `what` to the file `name`: "wasm" (the module), "bytecode" (the MIR as text),
    /// "stats" (MIR statistics), "json" (the application as JSON, with the MIR before
    /// complexification) or "json-complex" (with the MIR of real operations the module runs).
    /// Returns false if there is nothing to write.
    pub fn dump(&mut self, name: &str, what: &str) -> bool {
        match what {
            "wasm" | "scalar" => match &self.wasm {
                Some(wasm) => std::fs::write(name, wasm).is_ok(),
                None => false,
            },
            "bytecode" => {
                self.bytecode.dump(name);
                true
            }
            "stats" => {
                let size = self.wasm.as_ref().map_or(0, |w| w.len());
                self.bytecode.mir.print_stats(name, size);
                true
            }
            "json" => {
                // the MIR before complexification; a real application has only one
                let mir = self.original.as_ref().unwrap_or(&self.bytecode.mir);
                self.save_mir_json(name, mir)
            }
            "json-complex" => self.save_mir_json(name, &self.bytecode.mir),
            _ => false,
        }
    }

    /// The module's bytes (empty for `ty = "bytecode"`).
    pub fn dumps(&self) -> Vec<u8> {
        self.wasm.clone().unwrap_or_default()
    }

    pub fn measure(&self, what: &str) -> usize {
        match what {
            "wasm-size" | "ker-scalar-size" => self.wasm.as_ref().map_or(0, |w| w.len()),
            "mem-size" => self.prog.mem_size(),
            "mir-size" => self.bytecode.mir.code.ip,
            "mir-bytes" => self.bytecode.mir.code.buf.len(),
            "stack-size" => self.prog.builder.stack_size(),
            "version" => {
                let major: usize = env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(99);
                let minor: usize = env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(99);
                let patch: usize = env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(99);
                major * 10000 + minor * 100 + patch
            }
            _ => 0,
        }
    }

    /************************** save/load ******************************/

    const MAGIC: u64 = 0x40568795410d08e9;

    /// The version of the saved application (`.sjb`) `save` writes, symjit's. Version 5 (symjit
    /// 2.29.5) adds the library that wrote it (`PRODUCER`), the configuration's extended options
    /// and the kind of every function the program calls (`Config::call_kind`), which `load` checks
    /// against its configuration's functions.
    pub const SJB_VERSION: usize = 5;

    /// The library and version that write saved applications: `symjit-wasm 0.2.1`. (symjit writes
    /// `symjit 2.29.5` and so on.)
    pub const PRODUCER: &'static str = concat!("symjit-wasm ", env!("CARGO_PKG_VERSION"));

    /// The calls of a program with their kinds (`Config::call_kind`), sorted by name: what a
    /// saved application records (version 5).
    fn call_table(prog: &Program) -> Vec<(String, String)> {
        let config = prog.config();
        let mut calls: Vec<(String, String)> = prog
            .builder
            .ft
            .iter()
            .map(|name| (name.clone(), config.call_kind(name).to_string()))
            .collect();
        calls.sort();
        calls
    }

    /// Checks the calls of a loaded program against its configuration's functions (the
    /// `Defuns` of the configuration passed to `load`): every function a saved application calls
    /// must be defined, as the same kind of function it was compiled for (a sliced function as
    /// a sliced one, `Defuns::add_sliced_func`; an applet as an applet). `calls` is the saved table
    /// (version 5), or None for older files, which are checked for undefined functions only.
    fn check_calls(
        prog: &Program,
        calls: Option<&[(String, String)]>,
        producer: &str,
    ) -> Result<()> {
        let config = prog.config();
        let by = if producer.is_empty() {
            String::new()
        } else {
            format!(" (written by {})", producer)
        };

        let Some(calls) = calls else {
            let mut names: Vec<&String> = prog.builder.ft.iter().collect();
            names.sort();
            for name in names {
                if config.call_kind(name) == "undefined" {
                    return Err(anyhow!(
                        "the saved application{} calls `{}`, which is neither a function of \
                         symjit nor defined by the configuration (Defuns)",
                        by,
                        name
                    ));
                }
            }
            return Ok(());
        };

        for (name, saved) in calls {
            let now = config.call_kind(name);
            if now == saved {
                continue;
            }
            return Err(if saved == "builtin" {
                anyhow!(
                    "the saved application{} calls symjit's function `{}`, but the \
                     configuration defines a user function of that name ({})",
                    by,
                    name,
                    now
                )
            } else if saved == "applet" {
                anyhow!(
                    "the saved application{} calls `{}` as an applet, but the configuration \
                     defines it as {} (Defuns::add_applet defines it)",
                    by,
                    name,
                    now
                )
            } else if saved == "sliced" {
                anyhow!(
                    "the saved application{} calls `{}` as a sliced function, but the \
                     configuration defines it as {} (Defuns::add_sliced_func defines it)",
                    by,
                    name,
                    now
                )
            } else if now == "undefined" || now == "builtin" {
                anyhow!(
                    "the saved application{} calls the user function `{}` ({}), which the \
                     configuration does not define (Defuns)",
                    by,
                    name,
                    saved
                )
            } else {
                anyhow!(
                    "the saved application{} was compiled for `{}` as a {} function, but the \
                     configuration defines it as a {} function",
                    by,
                    name,
                    saved,
                    now
                )
            });
        }

        Ok(())
    }

    /// Loads a saved application (`.sjb`, from symjit 2.22 on or this crate) and compiles it
    /// into a module; `config` supplies the user-defined functions.
    pub fn load(stream: &mut impl Read, config: &Config) -> Result<Self> {
        Self::load_with_version(stream, config, 0)
    }

    /// Reads a saved application (`.sjb`) without compiling it: the program, the saved MIR
    /// (before `Complexifier` for complex models) and the real locations of a complex model.
    /// For code generators outside the crate (see `backend`).
    pub fn read_sjb(
        stream: &mut impl Read,
        config: &Config,
    ) -> Result<(Program, HashSet<Loc>, Mir)> {
        let parts = Self::read_parts(stream, config)?;
        // outside generators trust the MIR as this crate's do
        parts.mir.validate(&parts.prog)?;
        Ok((parts.prog, parts.reals, parts.mir))
    }

    /// The version of a saved application (`.sjb`) and the library that wrote it (empty before
    /// version 5), read from the start of the file.
    pub fn sjb_producer(stream: &mut impl Read) -> Result<(usize, String)> {
        let version = Self::read_header(stream)?;
        let producer = if version >= 5 {
            // after the body's length
            let mut bytes = [0u8; 8];
            stream.read_exact(&mut bytes)?;
            super::strings::read(stream)?
        } else {
            String::new()
        };
        Ok((version, producer))
    }

    /// A saved application (`.sjb`) as JSON (mir/json.rs: the "symjit-application" file), without
    /// compiling it: `what` is "json" (with the MIR before complexification) or "json-complex"
    /// (with the MIR of real operations). A saved complexified MIR has only "json-complex".
    pub fn sjb_mir_json(stream: &mut impl Read, config: &Config, what: &str) -> Result<String> {
        let SavedParts {
            prog,
            reals,
            mir,
            mask,
            producer,
            calls,
        } = Self::read_parts(stream, config)?;
        let complex = prog.config().is_complex();

        let mir = match what {
            "json" if mir.code.is_complexified => {
                return Err(anyhow!(
                    "a complexified MIR has no MIR before complexification (\"json-complex\" only)"
                ))
            }
            "json" => mir,
            "json-complex" if mir.code.is_complexified => mir,
            // as `with_mir` complexifies the MIR of a loaded application
            "json-complex" if complex => {
                Complexifier::new(&reals, prog.config().clone()).complexify(&mir)?
            }
            "json-complex" => mir,
            _ => {
                return Err(anyhow!(
                    "`what` is \"json\" or \"json-complex\", not {:?}",
                    what
                ))
            }
        };

        // the file's own producer and call table (computed for a file older than version 5)
        let producer = if producer.is_empty() {
            Self::PRODUCER.to_string()
        } else {
            producer
        };
        let calls = calls.unwrap_or_else(|| Self::call_table(&prog));
        let value =
            mir_mod::json::application_to_json(&prog, mask, &mir, &reals, &producer, &calls)?;
        Ok(serde_json::to_string(&value)?)
    }

    /// The application as JSON (mir/json.rs: the "symjit-application" file), with the MIR `save`
    /// writes. `from_json` reads it back.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.save_json()?)?)
    }

    /// The application of a "symjit-application" file (`to_json`, `dump(.., "json")`, or
    /// symjit's), compiled as `load` compiles a saved application; `config` supplies the
    /// user-defined functions. A file with a complexified MIR cannot be read back.
    pub fn from_json(text: &str, config: &Config) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        Self::load_json(&value, config, mir_mod::json::FORMAT_VERSION)
    }

    /// the MIR `save` writes: before complexification, unless `complexify` was called
    fn saved_mir(&self) -> &Mir {
        match &self.original {
            Some(mir) if !self.save_complexified => mir,
            _ => &self.bytecode.mir,
        }
    }

    /// a loaded application from its parts (a saved application's or a JSON file's); the mask
    /// of symjit's prepared machine-code kernels does not apply here
    fn from_parts(prog: Program, reals: HashSet<Loc>, mir: Mir, _mask: usize) -> Result<Self> {
        if mir.code.is_complexified {
            return Err(anyhow!(
                "sjb files with complexified IR cannot be read back."
            ));
        }

        // the code generator and the interpreter trust the MIR: a corrupt or hand-made file is
        // refused here
        mir.validate(&prog)?;

        Application::with_mir(prog, reals, mir)
    }

    // the magic number and the version of a saved application
    fn read_header(stream: &mut impl Read) -> Result<usize> {
        let mut bytes: [u8; 8] = [0; 8];

        stream.read_exact(&mut bytes)?;

        if u64::from_le_bytes(bytes) != Self::MAGIC {
            return Err(anyhow!("invalid magic number (Application)"));
        }

        stream.read_exact(&mut bytes)?;

        let version = u64::from_le_bytes(bytes);

        if version < 3 {
            return Err(anyhow!("invalid sjb version"));
        }

        if version > Self::SJB_VERSION as u64 {
            return Err(anyhow!(
                "sjb version {} was written by a newer symjit (this library, {}, reads versions \
                 3 to {})",
                version,
                Self::PRODUCER,
                Self::SJB_VERSION
            ));
        }

        Ok(version as usize)
    }

    // the parts of a saved application: the program, its reals, its MIR, the mask of its
    // prepared kernels, and (version 5) the library that wrote it and its call table
    fn read_parts(stream: &mut impl Read, config: &Config) -> Result<SavedParts> {
        let version = Self::read_header(stream)?;

        if version < 5 {
            return Self::read_body(stream, config, version);
        }

        // version 5: the length of the body, the body, and the checksum of everything before it,
        // checked before the body is parsed
        let body = read_checked_body(stream, version)?;
        let mut rest = &body[..];
        let parts = Self::read_body(&mut rest, config, version)?;
        if !rest.is_empty() {
            return Err(anyhow!(
                "{} bytes after the saved application's calls",
                rest.len()
            ));
        }
        Ok(parts)
    }

    // the parts after the header (version 5: the body, without its length and checksum)
    fn read_body(stream: &mut impl Read, config: &Config, version: usize) -> Result<SavedParts> {
        let mut bytes: [u8; 8] = [0; 8];

        let producer = if version >= 5 {
            super::strings::read(stream)?
        } else {
            String::new()
        };

        let prog = Program::load_with_version(stream, config, version)?;

        stream.read_exact(&mut bytes)?;
        let mask = u64::from_le_bytes(bytes) as usize;

        let mir = Mir::load_with_version(stream, prog.config(), version)?;

        let reals = load_reals(stream)?;

        let calls = if version >= 5 {
            stream.read_exact(&mut bytes)?;
            let n = u64::from_le_bytes(bytes);
            // the entries are read one by one: a corrupt count fails at the end of the file
            let mut calls = Vec::new();
            for _ in 0..n {
                let name = super::strings::read(stream)?;
                let kind = super::strings::read(stream)?;
                calls.push((name, kind));
            }
            Some(calls)
        } else {
            None
        };

        Ok(SavedParts {
            prog,
            reals,
            mir,
            mask,
            producer,
            calls,
        })
    }
}

/// FNV-1a (64 bits) of the bytes of `chunks`, in order: the checksum of saved applications
/// (version 5, as symjit's), against corruption (not a cryptographic hash)
pub fn fnv1a64(chunks: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for chunk in chunks {
        for b in chunk.iter() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

/// the header (magic number, version), the body's length, the body and the checksum of a saved
/// application (version 5)
fn write_checked(stream: &mut impl Write, magic: u64, version: u64, body: &[u8]) -> Result<()> {
    let mut head = Vec::with_capacity(24);
    head.extend_from_slice(&magic.to_le_bytes());
    head.extend_from_slice(&version.to_le_bytes());
    head.extend_from_slice(&(body.len() as u64).to_le_bytes());
    let sum = fnv1a64(&[&head, body]);
    stream.write_all(&head)?;
    stream.write_all(body)?;
    stream.write_all(&sum.to_le_bytes())?;
    Ok(())
}

/// The body of a saved application of version 5, after its header (magic number and version,
/// already read): its length, the body and the checksum, which must match. The body is read in
/// chunks, so that a corrupt length fails at the end of the file instead of allocating it.
fn read_checked_body(stream: &mut impl Read, version: usize) -> Result<Vec<u8>> {
    let mut bytes = [0u8; 8];
    stream.read_exact(&mut bytes)?;
    let len = u64::from_le_bytes(bytes);

    let mut body: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 65536];
    while (body.len() as u64) < len {
        let n = (len - body.len() as u64).min(chunk.len() as u64) as usize;
        stream
            .read_exact(&mut chunk[..n])
            .map_err(|_| anyhow!("the saved application is truncated"))?;
        body.extend_from_slice(&chunk[..n]);
    }

    stream
        .read_exact(&mut bytes)
        .map_err(|_| anyhow!("the saved application is truncated (no checksum)"))?;
    let head: Vec<u8> = [
        Application::MAGIC.to_le_bytes(),
        (version as u64).to_le_bytes(),
        len.to_le_bytes(),
    ]
    .concat();
    if fnv1a64(&[&head, &body]) != u64::from_le_bytes(bytes) {
        return Err(anyhow!(
            "the saved application is corrupt (its checksum does not match)"
        ));
    }
    Ok(body)
}

fn save_reals(stream: &mut impl Write, reals: &HashSet<Loc>) -> Result<()> {
    let num_elems = reals.len() as u64;
    stream.write_all(&num_elems.to_le_bytes())?;

    // sorted, so that the saved bytes do not depend on the iteration order of the HashSet
    let mut codes: Vec<u64> = reals
        .iter()
        .map(|r| match r {
            Loc::Mem(idx) => 0x100000000 | (*idx as u64),
            Loc::Stack(idx) => 0x200000000 | (*idx as u64),
            Loc::Param(idx) => 0x300000000 | (*idx as u64),
        })
        .collect();
    codes.sort_unstable();

    for b in codes {
        stream.write_all(&b.to_le_bytes())?;
    }

    Ok(())
}

fn load_reals(stream: &mut impl Read) -> Result<HashSet<Loc>> {
    let mut bytes: [u8; 8] = [0; 8];

    stream.read_exact(&mut bytes)?;
    let num_elems = u64::from_le_bytes(bytes);

    let mut reals: HashSet<Loc> = HashSet::new();

    for _ in 0..num_elems {
        stream.read_exact(&mut bytes)?;
        let b = u64::from_le_bytes(bytes);

        let r = match b >> 32 {
            1 => Loc::Mem((b & 0xffffffff) as u32),
            2 => Loc::Stack((b & 0xffffffff) as u32),
            3 => Loc::Param((b & 0xffffffff) as u32),
            _ => return Err(anyhow!("invalid loc")),
        };
        reals.insert(r);
    }

    Ok(reals)
}

impl Storage for Application {
    /// Writes the saved application (`.sjb` version 5, as symjit does): the magic number, the
    /// version, the length of the body, the body (the producer, the program, the prepared kernels,
    /// the MIR, the reals and the calls) and an FNV-1a checksum of everything before it.
    fn save(&self, stream: &mut impl Write) -> Result<()> {
        let mut body: Vec<u8> = Vec::new();
        super::strings::write(&mut body, Self::PRODUCER)?;

        self.prog.save(&mut body)?;

        // the mask of the prepared machine-code kernels: none here
        let mask: u64 = 0;
        body.write_all(&mask.to_le_bytes())?;

        self.saved_mir().save(&mut body)?;
        save_reals(&mut body, &self.reals)?;

        let calls = Self::call_table(&self.prog);
        body.write_all(&(calls.len() as u64).to_le_bytes())?;
        for (name, kind) in &calls {
            super::strings::write(&mut body, name)?;
            super::strings::write(&mut body, kind)?;
        }

        write_checked(stream, Self::MAGIC, Self::SJB_VERSION as u64, &body)
    }

    fn load_with_version(stream: &mut impl Read, config: &Config, _version: usize) -> Result<Self> {
        let parts = Self::read_parts(stream, config)?;
        Self::check_calls(&parts.prog, parts.calls.as_deref(), &parts.producer)?;
        Self::from_parts(parts.prog, parts.reals, parts.mir, parts.mask)
    }

    /// what `save` writes, as JSON (mir/json.rs): the "symjit-application" file
    fn save_json(&self) -> Result<serde_json::Value> {
        mir_mod::json::application_to_json(
            &self.prog,
            0,
            self.saved_mir(),
            &self.reals,
            Self::PRODUCER,
            &Self::call_table(&self.prog),
        )
    }

    /// the application of a "symjit-application" file, compiled as `load` compiles a saved one;
    /// `version` is unused (the file says its own)
    fn load_json(value: &serde_json::Value, config: &Config, _version: usize) -> Result<Self> {
        let parts = mir_mod::json::application_from_json(value, config)?;
        Self::check_calls(&parts.prog, parts.calls.as_deref(), &parts.producer)?;
        Self::from_parts(parts.prog, parts.reals, parts.mir, parts.mask)
    }
}

/// The parts of a saved application (`.sjb` or "symjit-application" JSON): its program, the reals
/// of a complex model, its MIR, the mask of symjit's prepared kernels, the library that wrote it
/// (empty before sjb version 5 and JSON format 2) and the kinds of the functions it calls (None
/// before them).
pub(crate) struct SavedParts {
    pub prog: Program,
    pub reals: HashSet<Loc>,
    pub mir: Mir,
    pub mask: usize,
    pub producer: String,
    pub calls: Option<Vec<(String, String)>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{var, Compiler, CompilerType, Config};

    #[test]
    fn sjb_fields_are_64_bit() {
        // a 32-bit build (WebAssembly) writes the files of a 64-bit one: every count is a u64
        let (x, y) = (var("x"), var("y"));
        let config = Config::new(CompilerType::Wasm, 0).unwrap();
        let app = Compiler::with_config(config)
            .compile(&[x.clone(), y.clone()], &[&(&x * &y) + &x.sin()])
            .unwrap();
        let mut bytes = Vec::new();
        app.save(&mut bytes).unwrap();
        assert_eq!(bytes[..8], Application::MAGIC.to_le_bytes());
        assert_eq!(bytes[8..16], 5u64.to_le_bytes());
        // the body's length, the body, the checksum
        let len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 24 + len + 8);
        let sum = fnv1a64(&[&bytes[..24 + len]]);
        assert_eq!(bytes[24 + len..], sum.to_le_bytes());
        // the producer, a short string (its length, then its bytes)
        let n = 1 + bytes[24] as usize;
        assert_eq!(&bytes[25..24 + n], Application::PRODUCER.as_bytes());
        // the Program header, then the Config: its magic, the options with the type (native)
        let c = 24 + n + 8;
        assert_eq!(bytes[c..c + 8], 0x802c3c77c7422e70u64.to_le_bytes());
        assert_eq!(bytes[c + 12..c + 16], [0, 0, 0, 0]);
        // the stack limit, the argument count and the extended options, as u64
        assert_eq!(bytes[c + 32..c + 40], 0u64.to_le_bytes());

        let restored = Application::load(&mut bytes.as_slice(), &app.config).unwrap();
        assert_eq!(restored.wasm(), app.wasm());
        assert_eq!(
            (restored.count_states, restored.count_obs),
            (app.count_states, app.count_obs)
        );
    }
}
