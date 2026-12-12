//! Ported from symjit 2.29.5 (tests/robustness_2295.rs, 7b0603d): errors instead of panics and
//! silent values.
//! - Symbolica's instruction text: truncated or garbage text, a constant that is not a number,
//!   or a constant index out of range is an error (before: panics, a skipped constant);
//! - the interpreter returns errors instead of panicking (compressed programs, undefined
//!   functions or labels) and runs recursion (before: a panic), up to `MAX_RECURSION` deep;
//! - `Config::set_defuns` twice adds the functions (before: a panic), and a cloned `Defuns` is
//!   freed once;
//! - the real `arg` is 0 or π (before: always 0).

use anyhow::Result;
use std::panic::{catch_unwind, AssertUnwindSafe};
use symjit_wasm::{Application, Compiler, Complex, Composer, Config, Defuns, Slot, Translator};

const TEXT: &str = "([('fun', ('out', 0), sin, [], [('param', 0)], False), \
    ('add', ('out', 1), [('param', 0), ('const', 0)], 0), \
    ('mul', ('out', 2), [('param', 1), ('const', 1)], 0)], 0, [1.5, -2/3])";

// a Symbolica model's options (cse, symbolica, compact, opt level 2), real
const OPT: u32 = 0x4 | 0x40 | 0x1000 | (2 << 8);

fn config(bytecode: bool, defuns: Option<Defuns>) -> Config {
    let mut config = Config::from_name(if bytecode { "bytecode" } else { "wasm" }, OPT).unwrap();
    if let Some(d) = defuns {
        config.set_defuns(d);
    }
    config
}

fn translate(text: &str, num_params: usize, c: Config) -> Result<Application> {
    Compiler::with_config(c).translate(text.to_string(), num_params)
}

fn interpret(app: &mut Application, args: &[f64], n: usize) -> Vec<f64> {
    let mut outs = vec![f64::NAN; n];
    app.interpret(args, &mut outs);
    outs
}

#[test]
fn truncated_or_garbage_text_is_an_error() {
    let mut texts: Vec<&str> = (0..TEXT.len()).map(|n| &TEXT[..n]).collect();
    texts.extend(["x", "(", "([", "([]", "'", "('a", "([('add'", "   ", "]])"]);
    for text in texts {
        for direct in [false, true] {
            let mut c = config(false, None);
            c.set_direct(direct);
            match catch_unwind(AssertUnwindSafe(|| translate(text, 2, c))) {
                Ok(r) => assert!(r.is_err(), "{text:?}: compiled"),
                Err(_) => panic!("panicked on {text:?}"),
            }
        }
    }
    assert!(translate(TEXT, 2, config(false, None)).is_ok());
}

#[test]
fn bad_constants_are_errors() {
    let add =
        |args: &str, consts: &str| format!("([('add', ('out', 0), [{args}], 0)], 0, [{consts}])");
    for (text, message) in [
        (
            add("('param', 0), ('const', 3)", "1.5"),
            "constant 3 is not defined",
        ),
        (
            add("('param', 0), ('const', 0)", ""),
            "constant 0 is not defined",
        ),
        (
            add("('param', 0), ('const', 0)", "'1'"),
            "constant 0: expects a number",
        ),
        (
            add("('param', 0), ('const', 1)", "1, '2'"),
            "constant 1: expects a number",
        ),
        (
            add("('param', 0), ('const', 0)", "abc"),
            "constant 0: expects a number",
        ),
    ] {
        for direct in [false, true] {
            let mut c = config(false, None);
            c.set_direct(direct);
            match catch_unwind(AssertUnwindSafe(|| translate(&text, 2, c))) {
                Ok(Ok(_)) => panic!("{text}: compiled"),
                Ok(Err(e)) => assert!(e.to_string().contains(message), "{text}: {e}"),
                Err(_) => panic!("{text}: panicked"),
            }
        }
    }
    // a comma before the bracket adds no constant
    let mut app = translate(
        &add("('param', 0), ('const', 0)", "1.5,"),
        1,
        config(true, None),
    )
    .unwrap();
    assert_eq!(interpret(&mut app, &[2.0], 1), [3.5]);
}

/// f(x) = x == 0 ? 1 : x * f(x - 1), or (`endless`) f(x) = f(x - 1)
fn factorial(endless: bool) -> Result<Application> {
    let mut df = Defuns::new();
    df.add_self("f");
    let mut ev = Translator::new(config(true, Some(df)));
    ev.set_num_params(1);
    ev.append_constant(Complex::new(-1.0, 0.0))?;
    ev.append_constant(Complex::new(1.0, 0.0))?;
    if endless {
        ev.append_add(&Slot::Temp(0), &[Slot::Param(0), Slot::Const(0)], 0)?;
        ev.append_fun(&Slot::Out(0), "f", &[Slot::Temp(0)], false)?;
        return ev.compile();
    }
    ev.append_if_else(&Slot::Param(0), 5)?;
    ev.append_add(&Slot::Temp(0), &[Slot::Param(0), Slot::Const(0)], 0)?;
    ev.append_fun(&Slot::Temp(1), "f", &[Slot::Temp(0)], false)?;
    ev.append_mul(&Slot::Temp(2), &[Slot::Param(0), Slot::Temp(1)], 0)?;
    ev.append_goto(7)?;
    ev.append_label(5)?;
    ev.append_assign(&Slot::Temp(3), &Slot::Const(1))?;
    ev.append_label(7)?;
    ev.append_join(
        &Slot::Out(0),
        &Slot::Param(0),
        &Slot::Temp(2),
        &Slot::Temp(3),
    )?;
    ev.compile()
}

#[test]
fn the_interpreter_runs_recursion() -> Result<()> {
    let mut app = factorial(false)?;
    assert_eq!(interpret(&mut app, &[6.0], 1), [720.0]);
    assert_eq!(interpret(&mut app, &[10.0], 1), [3628800.0]);

    // too deep: an error, NaN through `interpret`
    let mut app = factorial(true)?;
    let mut outs = [f64::NAN];
    let e = app.try_interpret(&[1.0], &mut outs).unwrap_err();
    assert!(e.to_string().contains("recursion deeper than"), "{e}");
    assert!(interpret(&mut app, &[1.0], 1)[0].is_nan());
    Ok(())
}

#[test]
fn set_defuns_twice_adds_the_functions() -> Result<()> {
    let mut d = Defuns::new();
    d.add_sliced_func::<f64>("f", Box::new(|a: &[f64]| 2.0 * a[0]))?;
    let mut e = Defuns::new();
    e.add_sliced_func::<f64>("g", Box::new(|a: &[f64]| a[0] + 1.0))?;
    e.add_func("h", 1)?;
    // a clone shares the closures: dropping both frees them once
    drop(e.clone());

    let mut c = config(true, Some(d));
    c.set_defuns(e);
    let text = "([('external_fun', ('out', 0), f, [('param', 0)]), \
        ('external_fun', ('out', 1), g, [('param', 0)])], 0, [])";
    let mut app = translate(text, 1, c)?;
    assert_eq!(interpret(&mut app, &[3.0], 2), [6.0, 4.0]);
    Ok(())
}

#[test]
fn real_arg_is_zero_or_pi() -> Result<()> {
    let pi = std::f64::consts::PI;
    let mut app = translate(
        "([('fun', ('out', 0), arg, [], [('param', 0)], True)], 0, [])",
        1,
        config(true, None),
    )?;
    let got: Vec<f64> = [-2.0, 2.0, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY]
        .iter()
        .map(|x| interpret(&mut app, &[*x], 1)[0])
        .collect();
    assert_eq!(got, [pi, 0.0, pi, 0.0, 0.0, pi]);
    assert!(interpret(&mut app, &[f64::NAN], 1)[0].is_nan());
    Ok(())
}
