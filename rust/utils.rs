use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read, Write};

use super::config::Config;

/// Saving and loading: the binary form (`save`, `load_with_version`: the `.sjb` file) and the JSON
/// form (`save_json`, `load_json`: the "symjit-application" file, mir/json.rs). Each part writes
/// and reads its own fields and those of its parts, in both forms. `config` supplies what neither
/// form holds (the defined functions, `Config::df`); `version` is the file's format version.
pub trait Storage: Sized {
    fn save(&self, stream: &mut impl Write) -> Result<()>;
    fn load_with_version(stream: &mut impl Read, config: &Config, version: usize) -> Result<Self>;

    /// this part as JSON (none by default: machine code has no JSON form)
    fn save_json(&self) -> Result<serde_json::Value> {
        Err(anyhow::anyhow!(
            "{} has no JSON form",
            std::any::type_name::<Self>()
        ))
    }

    /// this part from its JSON (`save_json`'s value)
    fn load_json(_value: &serde_json::Value, _config: &Config, _version: usize) -> Result<Self> {
        Err(anyhow::anyhow!(
            "{} has no JSON form",
            std::any::type_name::<Self>()
        ))
    }
}

pub fn bool_to_f64(b: bool) -> f64 {
    const T: f64 = f64::from_bits(!0);
    const F: f64 = f64::from_bits(0);
    if b {
        T
    } else {
        F
    }
}

/// aligns at a multiple of 32 (to cover different ABIs)
pub fn align_stack(n: u32) -> u32 {
    n + 16 - (n & 15)
}

/*****************************************/

#[derive(PartialEq)]
#[allow(unused)]
pub enum DataType {
    F32,
    F64,
}

#[derive(Copy, Clone, PartialEq, Hash, Eq, Serialize, Deserialize)]
pub enum Reg {
    Ret,
    Temp,
    Gen(u8),
    Left,
    Right,
    Static(u32),
}

impl fmt::Debug for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reg::Ret => write!(f, "%$"),
            Reg::Left => write!(f, "%l"),
            Reg::Right => write!(f, "%r"),
            Reg::Temp => write!(f, "%t"),
            Reg::Gen(r) => write!(f, "%{}", r),
            Reg::Static(r) => write!(f, "σ{}", r),
        }
    }
}

pub fn reg(r: u8) -> Reg {
    Reg::Gen(r)
}
