//! symjit-wasm end to end: models are compiled into modules, validated with wabt's
//! `wasm-validate` and run in Node through js/symjit.mjs (tests/runner.mjs). Their outputs are
//! compared with symjit's JIT (`stable`, a dev-dependency) and with the crate's bytecode
//! interpreter. The steps that need `node` or `wasm-validate` are skipped when the tool is not
//! on PATH.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use symjit_wasm as sw;
use symjit_wasm::Storage;

const POINTS: [[f64; 3]; 4] = [
    [0.5, 2.0, 0.25],
    [-1.25, 0.75, 1.5],
    [1.5, -0.5, 0.125],
    [0.0, 3.0, -0.75],
];

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("wasm")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn have(tool: &str) -> bool {
    let ok = Command::new(tool)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("skipped: `{}` is not available", tool);
    }
    ok
}

/****************************** models ******************************/

// the same model in both crates (symjit-wasm and symjit)
macro_rules! trig {
    ($c:ident) => {{
        // sin(x)*y + exp(-x*x), cos(y)/(1 + x*x), x*y - z
        let (x, y, z) = ($c::var("x"), $c::var("y"), $c::var("z"));
        let one = $c::Expr::from(1.0);
        let a = &(&x.sin() * &y) + &(-&(&x * &x)).exp();
        let b = &y.cos() / &(&one + &(&x * &x));
        let c = &(&x * &y) - &z;
        (vec![x, y, z], vec![a, b, c])
    }};
}

macro_rules! rational {
    ($c:ident) => {{
        // rational functions and square roots only: exact in WebAssembly
        let (x, y, z) = ($c::var("x"), $c::var("y"), $c::var("z"));
        let one = $c::Expr::from(1.0);
        let a = &(&(&x * &x) - &(&y * &z)) / &(&one + &(&z * &z));
        let b = &(&(&x * &y).sqrt() + &z) * &(&x - &$c::Expr::from(0.75));
        let c = &(&one / &(&(&(&x * &x) + &(&y * &y)) + &one)) - &z;
        (vec![x, y, z], vec![a, b, c])
    }};
}

macro_rules! big {
    ($c:ident) => {{
        // sum of (k x + y)^2 / (1 + z^2 k), k = 1..39: register pressure
        let (x, y, z) = ($c::var("x"), $c::var("y"), $c::var("z"));
        let one = $c::Expr::from(1.0);
        let mut s = $c::Expr::from(0.0);
        let mut t = $c::Expr::from(1.0);
        for k in 1..40 {
            let k = $c::Expr::from(k as f64);
            let u = &(&k * &x) + &y;
            s = &s + &(&(&u * &u) / &(&one + &(&(&z * &z) * &k)));
            t = &t * &(&one + &(&u / &(&k * &k)));
        }
        (vec![x, y, z], vec![s, t])
    }};
}

fn config(opt_level: u8) -> sw::Config {
    let mut config = sw::Config::new(sw::CompilerType::Wasm, 0).unwrap();
    config.set_opt_level(opt_level);
    config.set_cse(true);
    config
}

fn jit_config(opt_level: u8) -> symjit::Config {
    let mut config = symjit::Config::new(symjit::CompilerType::Native, 0).unwrap();
    config.set_opt_level(opt_level);
    config.set_cse(true);
    config.set_fastmath(false);
    config
}

// the option word of a Symbolica model (symjit's `compile_evaluator`)
fn symbolica_opt(opt_level: u32, complex: bool) -> u32 {
    let cse = 0x4;
    let symbolica = 0x40;
    let compact = 0x1000;
    cse | symbolica | compact | if complex { 0x20 } else { 0 } | (opt_level << 8)
}

/****************************** running ******************************/

fn write_module(d: &Path, name: &str, wasm: &[u8]) -> PathBuf {
    let path = d.join(format!("{}.wasm", name));
    std::fs::write(&path, wasm).unwrap();
    if have("wasm-validate") {
        let out = Command::new("wasm-validate").arg(&path).output().unwrap();
        assert!(
            out.status.success(),
            "{}: {}",
            name,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    path
}

fn encode(x: f64) -> Value {
    if x.is_finite() && !(x == 0.0 && x.is_sign_negative()) {
        json!(x)
    } else if x == 0.0 {
        json!("-0")
    } else if x.is_nan() {
        json!("NaN")
    } else if x > 0.0 {
        json!("Infinity")
    } else {
        json!("-Infinity")
    }
}

fn decode(v: &Value) -> f64 {
    match v {
        Value::String(s) => match s.as_str() {
            "-0" => -0.0,
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            s => panic!("unexpected value {}", s),
        },
        v => v.as_f64().unwrap(),
    }
}

fn points(points: &[Vec<f64>]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|p| Value::Array(p.iter().map(|x| encode(*x)).collect()))
            .collect(),
    )
}

/// Runs the requests (see tests/runner.mjs) in Node; None without node.
fn node(requests: Vec<Value>) -> Option<Vec<Value>> {
    if !have("node") {
        return None;
    }
    let runner = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/runner.mjs");
    let mut child = Command::new("node")
        .arg(runner)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(Value::Array(requests).to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    Some(answer.as_array().unwrap().clone())
}

/// The outputs of one request; panics on an error.
fn obs(answer: &Value) -> Vec<Vec<f64>> {
    if let Some(e) = answer.get("error") {
        panic!("{}", e);
    }
    answer["obs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_array().unwrap().iter().map(decode).collect())
        .collect()
}

fn run(module: &Path, kind: &str, pts: &[Vec<f64>], host: Value) -> Option<Vec<Vec<f64>>> {
    let req = json!({"module": module, "kind": kind, "points": points(pts), "host": host});
    node(vec![req]).map(|a| obs(&a[0]))
}

fn close(a: &[Vec<f64>], b: &[Vec<f64>], rtol: f64) {
    assert_eq!(a.len(), b.len());
    for (ra, rb) in a.iter().zip(b) {
        assert_eq!(ra.len(), rb.len());
        for (x, y) in ra.iter().zip(rb) {
            assert!(
                (x - y).abs() <= rtol * y.abs().max(1e-300),
                "{:?} != {:?}",
                a,
                b
            );
        }
    }
}

// the bits of the outputs, with every NaN as the same one: WebAssembly does not specify the
// sign and payload of a NaN result
fn bits(a: &[Vec<f64>]) -> Vec<Vec<u64>> {
    a.iter()
        .map(|r| {
            r.iter()
                .map(|x| if x.is_nan() { f64::NAN } else { *x }.to_bits())
                .collect()
        })
        .collect()
}

fn pts() -> Vec<Vec<f64>> {
    POINTS.iter().map(|p| p.to_vec()).collect()
}

/// A model of states on the crate's bytecode interpreter.
fn interpret(app: &mut sw::Application, pts: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let (s, o) = (app.count_states, app.count_obs);
    pts.iter()
        .map(|p| {
            let mem = app.bytecode.mem_mut();
            mem.fill(0.0);
            mem[..s].copy_from_slice(p);
            app.bytecode.exec(&[0.0]);
            app.bytecode.mem()[s..s + o].to_vec()
        })
        .collect()
}

/****************************** tests ******************************/

#[test]
fn expr_models_match_the_jit() {
    let d = dir("expr");
    for opt_level in [0, 1, 2, 3] {
        for (name, exact) in [("trig", false), ("rational", true), ("big", true)] {
            let (states, obs) = match name {
                "trig" => trig!(sw),
                "rational" => rational!(sw),
                _ => big!(sw),
            };
            let mut app = sw::Compiler::with_config(config(opt_level))
                .compile(&states, &obs)
                .unwrap();
            let module = write_module(&d, &format!("{}{}", name, opt_level), app.wasm().unwrap());

            let (states, obs) = match name {
                "trig" => trig!(symjit),
                "rational" => rational!(symjit),
                _ => big!(symjit),
            };
            let mut jit = symjit::Compiler::with_config(jit_config(opt_level))
                .compile(&states, &obs)
                .unwrap();
            let reference: Vec<Vec<f64>> = POINTS.iter().map(|p| jit.call(p)).collect();
            let interpreted = interpret(&mut app, &pts());

            if let Some(obs) = run(&module, "call", &pts(), json!({})) {
                let what = format!("{} at opt level {}", name, opt_level);
                if exact {
                    assert_eq!(bits(&obs), bits(&reference), "{}", what);
                    assert_eq!(bits(&obs), bits(&interpreted), "{}", what);
                } else {
                    // JavaScript's Math functions are not Rust's (or glibc's)
                    close(&obs, &reference, 1e-14);
                    close(&obs, &interpreted, 1e-14);
                }
            }
        }
    }
}

#[test]
fn fast_export() {
    // one observable and no parameters: the module also exports `fast(x, y, z)`
    let d = dir("fast");
    let (states, obs) = rational!(sw);
    let app = sw::Compiler::with_config(config(2))
        .compile(&states, &obs[..1])
        .unwrap();
    assert!(app.has_fast());
    let module = write_module(&d, "one", app.wasm().unwrap());
    let (states, obs) = rational!(symjit);
    let mut jit = symjit::Compiler::with_config(jit_config(2))
        .compile(&states, &obs[..1])
        .unwrap();
    let reference: Vec<Vec<f64>> = POINTS.iter().map(|p| jit.call(p)).collect();
    if let Some(fast) = run(&module, "fast", &pts(), json!({})) {
        assert_eq!(bits(&fast), bits(&reference));
        let call = run(&module, "call", &pts(), json!({})).unwrap();
        assert_eq!(bits(&call), bits(&reference));
    }
}

// a Symbolica evaluator's instructions, in the text form of `Compiler::translate`:
// arithmetic, powers and a division of the inputs (exact) ...
const ARITHMETIC: &str = "([\
    ('add', ('temp', 0), [('param', 0), ('param', 1), ('const', 0)], 0),\
    ('mul', ('temp', 1), [('temp', 0), ('param', 2), ('param', 0)], 0),\
    ('div', ('temp', 2), ('temp', 1), ('param', 1), False, False),\
    ('pow', ('temp', 3), ('param', 2), 3, False),\
    ('pow', ('temp', 4), ('temp', 0), -2, False),\
    ('add', ('out', 0), [('temp', 2), ('temp', 3)], 0),\
    ('mul', ('out', 1), [('temp', 4), ('const', 1)], 0),\
    ('assign', ('out', 2), ('temp', 1))\
    ], 5, [3/4, 5/2])";

// ... math functions ...
const FUNCTIONS: &str = "([\
    ('fun', ('temp', 0), sin, [], [('param', 0)], False),\
    ('fun', ('temp', 1), exp, [], [('param', 1)], False),\
    ('fun', ('temp', 2), log, [], [('param', 2)], False),\
    ('fun', ('temp', 3), sqrt, [], [('param', 0)], False),\
    ('mul', ('out', 0), [('temp', 0), ('temp', 1)], 0),\
    ('add', ('out', 1), [('temp', 2), ('temp', 3)], 0)\
    ], 4, [])";

// ... and a branch: out0 = p0 < p1 ? p0 * p2 : p1 + p2 (the condition from symjit's `lt`)
const BRANCH: &str = "([\
    ('fun', ('temp', 0), lt, [], [('param', 0), ('param', 1)], True),\
    ('if_else', ('temp', 0), 0),\
    ('mul', ('temp', 1), [('param', 0), ('param', 2)], 3),\
    ('goto', 1),\
    ('label', 0),\
    ('add', ('temp', 2), [('param', 1), ('param', 2)], 3),\
    ('label', 1),\
    ('join', ('out', 0), ('temp', 0), ('temp', 1), ('temp', 2))\
    ], 3, [])";

fn translate(text: &str, opt: u32, df: Option<sw::Defuns>) -> sw::Application {
    let mut config = sw::Config::from_name("wasm", opt).unwrap();
    if let Some(df) = df {
        config.set_defuns(df);
    }
    sw::Compiler::with_config(config)
        .translate(text.to_string(), 3)
        .unwrap()
}

fn jit_translate(text: &str, opt: u32) -> symjit::Application {
    symjit::Compiler::with_config(symjit::Config::from_name("native", opt).unwrap())
        .translate(text.to_string(), 3)
        .unwrap()
}

#[test]
fn symbolica_models_match_the_jit() {
    let d = dir("symbolica");
    for (name, text, exact, complex) in [
        ("arithmetic", ARITHMETIC, true, false),
        ("functions", FUNCTIONS, false, false),
        ("arithmetic_c", ARITHMETIC, true, true),
        ("functions_c", FUNCTIONS, false, true),
    ] {
        for opt_level in [0, 1, 2, 3] {
            let opt = symbolica_opt(opt_level, complex);
            let mut app = translate(text, opt, None);
            let module = write_module(&d, &format!("{}{}", name, opt_level), app.wasm().unwrap());
            let jit = jit_translate(text, opt);
            let what = format!("{} at opt level {}", name, opt_level);

            // the inputs of a point: three reals, or three complex numbers (re, im)
            let inputs: Vec<Vec<f64>> = POINTS
                .iter()
                .map(|p| {
                    if complex {
                        p.iter().flat_map(|x| [*x + 0.5, *x * 0.25 - 1.0]).collect()
                    } else {
                        p.iter().map(|x| x.abs() + 0.5).collect()
                    }
                })
                .collect();
            let n_out = if text == ARITHMETIC { 3 } else { 2 };
            let reference: Vec<Vec<f64>> = inputs
                .iter()
                .map(|p| {
                    if complex {
                        let args: Vec<num_complex::Complex<f64>> = p
                            .chunks(2)
                            .map(|c| num_complex::Complex::new(c[0], c[1]))
                            .collect();
                        let mut outs = vec![num_complex::Complex::new(0.0, 0.0); n_out];
                        jit.evaluate(&args, &mut outs);
                        outs.iter().flat_map(|z| [z.re, z.im]).collect()
                    } else {
                        let mut outs = vec![0.0; n_out];
                        jit.evaluate(p, &mut outs);
                        outs
                    }
                })
                .collect();
            let interpreted: Vec<Vec<f64>> = inputs
                .iter()
                .map(|p| {
                    let mut outs = vec![0.0; n_out * if complex { 2 } else { 1 }];
                    app.interpret(p, &mut outs);
                    outs
                })
                .collect();

            for kind in ["evaluate", "matrix"] {
                if let Some(obs) = run(&module, kind, &inputs, json!({})) {
                    if exact {
                        assert_eq!(bits(&obs), bits(&reference), "{} ({})", what, kind);
                        assert_eq!(bits(&obs), bits(&interpreted), "{} ({})", what, kind);
                    } else {
                        close(&obs, &reference, 1e-14);
                        close(&obs, &interpreted, 1e-14);
                    }
                }
            }
        }
    }
}

#[test]
fn branches_match_the_jit() {
    let d = dir("branch");
    for opt_level in [0, 1, 2, 3] {
        let opt = symbolica_opt(opt_level, false);
        let app = translate(BRANCH, opt, None);
        let module = write_module(&d, &format!("branch{}", opt_level), app.wasm().unwrap());
        let jit = jit_translate(BRANCH, opt);
        let inputs: Vec<Vec<f64>> = pts();
        let reference: Vec<Vec<f64>> = inputs
            .iter()
            .map(|p| {
                let mut outs = vec![0.0];
                jit.evaluate(p, &mut outs);
                outs
            })
            .collect();
        // both sides of the branch are taken
        let taken: Vec<bool> = inputs.iter().map(|p| p[0] < p[1]).collect();
        assert!(taken.contains(&true) && taken.contains(&false));
        if let Some(obs) = run(&module, "evaluate", &inputs, json!({})) {
            assert_eq!(bits(&obs), bits(&reference), "opt level {}", opt_level);
        }
    }
}

#[test]
fn user_functions_are_imported() {
    // functions declared in `Defuns` are imported from the module "symjit" and supplied by
    // the host
    let d = dir("defuns");
    let real = "([\
        ('external_fun', ('temp', 0), hyp, [('param', 0), ('param', 1)]),\
        ('external_fun', ('temp', 1), sq, [('param', 2)]),\
        ('add', ('out', 0), [('temp', 0), ('temp', 1)], 3)\
        ], 2, [])";
    let mut df = sw::Defuns::new();
    df.add_func("hyp", 2).unwrap();
    df.add_unary("sq").unwrap();
    let app = translate(real, symbolica_opt(2, false), Some(df));
    let module = write_module(&d, "real", app.wasm().unwrap());
    let host = json!({"hyp": "(x, y) => Math.hypot(x, y)", "sq": "(x) => x * x"});
    let reference: Vec<Vec<f64>> = POINTS
        .iter()
        .map(|p| vec![p[0].hypot(p[1]) + p[2] * p[2]])
        .collect();
    if let Some(obs) = run(&module, "evaluate", &pts(), host) {
        close(&obs, &reference, 1e-15);
    }

    let complex = "([\
        ('external_fun', ('temp', 0), twice, [('param', 0)]),\
        ('mul', ('out', 0), [('temp', 0), ('param', 1)], 0)\
        ], 1, [])";
    let mut df = sw::Defuns::new();
    df.add_unary_complex("twice").unwrap();
    let app = translate(complex, symbolica_opt(2, true), Some(df));
    let module = write_module(&d, "complex", app.wasm().unwrap());
    let host = json!({"cplx_twice": "(re, im) => [2 * re, 2 * im]"});
    let inputs: Vec<Vec<f64>> = POINTS
        .iter()
        // three complex inputs (`translate`), the third unused
        .map(|p| vec![p[0], p[1], p[2], 0.5, 0.0, 0.0])
        .collect();
    let reference: Vec<Vec<f64>> = inputs
        .iter()
        .map(|p| {
            let z = num_complex::Complex::new(2.0 * p[0], 2.0 * p[1])
                * num_complex::Complex::new(p[2], p[3]);
            vec![z.re, z.im]
        })
        .collect();
    if let Some(obs) = run(&module, "evaluate", &inputs, host) {
        close(&obs, &reference, 1e-15);
    }

    // an `Expr` model (as SymPy models) calling them
    let (x, y, z) = (sw::var("x"), sw::var("y"), sw::var("z"));
    let obs = &sw::Expr::binary("hyp", &x, &y) - &sw::Expr::unary("sq", &z);
    let mut df = sw::Defuns::new();
    df.add_func("hyp", 2).unwrap();
    df.add_unary("sq").unwrap();
    let mut config = config(2);
    config.set_defuns(df);
    let app = sw::Compiler::with_config(config)
        .compile(&[x, y, z], &[obs])
        .unwrap();
    let expr = write_module(&d, "expr", app.wasm().unwrap());
    let host = json!({"hyp": "(x, y) => Math.hypot(x, y)", "sq": "(x) => x * x"});
    let reference: Vec<Vec<f64>> = POINTS
        .iter()
        .map(|p| vec![p[0].hypot(p[1]) - p[2] * p[2]])
        .collect();
    if let Some(obs) = run(&expr, "call", &pts(), host) {
        close(&obs, &reference, 1e-15);
    }

    // a host that lacks the function cannot instantiate the module
    if let Some(answer) = node(vec![
        json!({"module": module, "kind": "evaluate", "points": points(&inputs)}),
    ]) {
        let e = answer[0]["error"].as_str().unwrap();
        assert!(
            e.contains("no host implementation for: cplx_twice"),
            "{}",
            e
        );
    }
}

#[test]
fn invalid_functions_are_rejected() {
    let mut df = sw::Defuns::new();
    assert!(df.add_func("f3", 3).is_err());
    // operators cannot be redefined (a math function's name can: it shadows the function)
    assert!(df.add_func("floor", 1).is_err());
    assert!(df.add_func("sin", 1).is_ok());
    // an undeclared function
    let text = "([('external_fun', ('out', 0), nowhere, [('param', 0)])], 0, [])";
    let mut config = sw::Config::from_name("wasm", symbolica_opt(2, false)).unwrap();
    config.set_defuns(sw::Defuns::new());
    assert!(sw::Compiler::with_config(config)
        .translate(text.to_string(), 1)
        .is_err());
}

#[test]
fn modules_describe_their_calls() {
    let (states, obs) = trig!(sw);
    let app = sw::Compiler::with_config(config(2))
        .compile(&states, &obs)
        .unwrap();
    let wasm = app.wasm().unwrap();
    let d = dir("shape");
    let module = write_module(&d, "trig", wasm);
    if let Some(answer) = node(vec![
        json!({"module": module, "kind": "call", "points": points(&pts())}),
    ]) {
        let shape = &answer[0]["shape"];
        assert_eq!(shape["states"], 3);
        assert_eq!(shape["obs"], 3);
        assert_eq!(shape["params"], 0);
        assert_eq!(shape["complex"], false);
        assert_eq!(shape["fast"], false);
        let imports: Vec<&str> = answer[0]["imports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for f in ["sin", "cos", "exp"] {
            assert!(imports.contains(&f), "{:?}", imports);
        }
    }
    // the applet holds the module and the shape
    let applet = app.seal().unwrap();
    assert_eq!(
        (applet.count_states, applet.count_obs, applet.has_fast),
        (3, 3, false)
    );
    assert!(applet.wasm().starts_with(b"\0asm\x01\0\0\0"));

    // a bytecode application has no module
    let (states, obs) = trig!(sw);
    let config = sw::Config::new(sw::CompilerType::ByteCode, 0).unwrap();
    let app = sw::Compiler::with_config(config)
        .compile(&states, &obs)
        .unwrap();
    assert!(app.wasm().is_none());
    assert!(app.seal().is_err());
}

#[test]
fn sjb_files_are_exchanged_with_symjit() {
    let d = dir("sjb");
    let reference = {
        let (states, obs) = big!(symjit);
        let mut jit = symjit::Compiler::with_config(jit_config(3))
            .compile(&states, &obs)
            .unwrap();
        // saved by symjit (machine code for this machine), loaded here
        let mut bytes = Vec::new();
        symjit::Storage::save(&jit, &mut bytes).unwrap();
        std::fs::write(d.join("from_symjit.sjb"), &bytes).unwrap();
        POINTS.iter().map(|p| jit.call(p)).collect::<Vec<_>>()
    };
    let bytes = std::fs::read(d.join("from_symjit.sjb")).unwrap();
    let config = sw::Config::new(sw::CompilerType::Wasm, 0).unwrap();
    let app = sw::Application::load(&mut bytes.as_slice(), &config).unwrap();
    let module = write_module(&d, "from_symjit", app.wasm().unwrap());
    if let Some(obs) = run(&module, "call", &pts(), json!({})) {
        assert_eq!(bits(&obs), bits(&reference));
    }

    // saved here, loaded back (the same module) and by symjit (the same results)
    let mut saved = Vec::new();
    app.save(&mut saved).unwrap();
    let again = sw::Application::load(&mut saved.as_slice(), &config).unwrap();
    assert_eq!(again.wasm(), app.wasm());
    let jit_config = symjit::Config::new(symjit::CompilerType::Native, 0).unwrap();
    let mut jit = symjit::Application::load(&mut saved.as_slice(), &jit_config).unwrap();
    let obs: Vec<Vec<f64>> = POINTS.iter().map(|p| jit.call(p)).collect();
    assert_eq!(bits(&obs), bits(&reference));

    // a complex Symbolica model, both ways
    let opt = symbolica_opt(2, true);
    let app = translate(FUNCTIONS, opt, None);
    let mut saved = Vec::new();
    app.save(&mut saved).unwrap();
    let again = sw::Application::load(&mut saved.as_slice(), &config).unwrap();
    assert_eq!(again.wasm(), app.wasm());
    let jit = symjit::Application::load(&mut saved.as_slice(), &jit_config).unwrap();
    let args = [
        num_complex::Complex::new(0.5, -0.25),
        num_complex::Complex::new(1.5, 0.75),
        num_complex::Complex::new(2.0, 1.0),
    ];
    let mut outs = vec![num_complex::Complex::new(0.0, 0.0); 2];
    jit.evaluate(&args, &mut outs);
    let mut wasm_app = again;
    let mut interpreted = vec![num_complex::Complex::new(0.0, 0.0); 2];
    wasm_app.interpret(&args, &mut interpreted);
    for (a, b) in outs.iter().zip(&interpreted) {
        assert!((a - b).norm() <= 1e-14 * a.norm());
    }
}

#[test]
fn json_files_are_exchanged_with_symjit() {
    // the "symjit-application" JSON form (symjit 2.29), both ways
    let d = dir("json");
    let (states, obs) = big!(symjit);
    let mut jit = symjit::Compiler::with_config(jit_config(3))
        .compile(&states, &obs)
        .unwrap();
    let reference: Vec<Vec<f64>> = POINTS.iter().map(|p| jit.call(p)).collect();
    let text = jit.to_json().unwrap();

    let config = sw::Config::new(sw::CompilerType::Wasm, 0).unwrap();
    let app = sw::Application::from_json(&text, &config).unwrap();
    let module = write_module(&d, "from_symjit", app.wasm().unwrap());
    if let Some(obs) = run(&module, "call", &pts(), json!({})) {
        assert_eq!(bits(&obs), bits(&reference));
    }

    // written here: symjit's file but for the writer (version, producer) and the prepared machine-code
    // kernels (none here); read back to the same module and by symjit
    let ours = app.to_json().unwrap();
    let strip = |text: &str| {
        let mut v: Value = serde_json::from_str(text).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("symjit_version");
        o.remove("producer");
        o.remove("prepared");
        v
    };
    assert_eq!(strip(&ours), strip(&text));
    let again = sw::Application::from_json(&ours, &config).unwrap();
    assert_eq!(again.wasm(), app.wasm());
    let jit_config = symjit::Config::new(symjit::CompilerType::Native, 0).unwrap();
    let mut jit = symjit::Application::from_json(&ours, &jit_config).unwrap();
    let obs: Vec<Vec<f64>> = POINTS.iter().map(|p| jit.call(p)).collect();
    assert_eq!(bits(&obs), bits(&reference));

    // a complex model: "json" keeps the complex MIR, "json-complex" (or `complexify`) the
    // real MIR, which cannot be read back
    let mut app = translate(FUNCTIONS, symbolica_opt(2, true), None);
    let path = d.join("complex.json");
    assert!(app.dump(path.to_str().unwrap(), "json"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, app.to_json().unwrap());
    let again = sw::Application::from_json(&text, &config).unwrap();
    assert_eq!(again.wasm(), app.wasm());
    assert!(app.dump(path.to_str().unwrap(), "json-complex"));
    app.complexify().unwrap();
    let complexified = app.to_json().unwrap();
    assert_eq!(complexified, std::fs::read_to_string(&path).unwrap());
    assert!(sw::Application::from_json(&complexified, &config).is_err());
}

/// The crate compiled to WebAssembly (as for a browser) compiles models in Node; the modules
/// it writes compute the bits of the modules compiled natively.
#[test]
fn compiler_runs_in_webassembly() {
    if !have("node") {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wasm32-build");
    let out = Command::new(env!("CARGO"))
        .args([
            "build",
            "--release",
            "--offline",
            "--target",
            "wasm32-unknown-unknown",
            "--features",
            "sympy",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("wasm32-unknown-unknown") && err.contains("not installed") {
            eprintln!("skipped: the wasm32-unknown-unknown target is not installed");
            return;
        }
        panic!("{}", err);
    }
    let compiler = target.join("wasm32-unknown-unknown/release/symjit_wasm.wasm");

    let d = dir("in-wasm");
    let mut requests = Vec::new();
    let mut expected = Vec::new();
    for (name, text, complex) in [
        ("arithmetic", ARITHMETIC, false),
        ("functions", FUNCTIONS, false),
        ("branch", BRANCH, false),
        ("arithmetic_c", ARITHMETIC, true),
    ] {
        let opt = symbolica_opt(2, complex);
        let inputs: Vec<Vec<f64>> = POINTS
            .iter()
            .map(|p| {
                if complex {
                    p.iter().flat_map(|x| [*x + 0.5, *x * 0.25 - 1.0]).collect()
                } else {
                    p.iter().map(|x| x.abs() + 0.5).collect()
                }
            })
            .collect();
        let native = write_module(&d, name, translate(text, opt, None).wasm().unwrap());
        expected.push(run(&native, "evaluate", &inputs, json!({})).unwrap());
        requests.push(json!({"name": name, "text": text, "opt": opt, "points": points(&inputs)}));
    }
    // a SymPy model (the JSON of symjit's Python package): x y + sq(x), sq from the host
    let var = |name: &str| json!({"type": "Var", "name": name});
    let model = json!({
        "iv": {"name": "t"}, "params": [], "states": [{"name": "x"}, {"name": "y"}],
        "algs": [], "odes": [],
        "obs": [{"lhs": var("$0"), "rhs": {"type": "Tree", "op": "plus", "args": [
            {"type": "Tree", "op": "times", "args": [var("x"), var("y")]},
            {"type": "Tree", "op": "sq", "args": [var("x")]}
        ]}}]
    });
    let xy: Vec<Vec<f64>> = POINTS.iter().map(|p| p[..2].to_vec()).collect();
    expected.push(xy.iter().map(|p| vec![p[0] * p[1] + p[0] * p[0]]).collect());
    requests.push(json!({
        "name": "sympy", "json": model.to_string(), "opt": symbolica_opt(2, false),
        "points": points(&xy), "functions": {"sq": 1}, "host": {"sq": "(x) => x * x"}
    }));

    let script = root.join("tests/compiler_test.mjs");
    let mut child = Command::new("node")
        .arg(script)
        .arg(&compiler)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(Value::Array(requests).to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(answer["version"].as_str().unwrap().starts_with("0."));
    for (a, e) in answer["results"].as_array().unwrap().iter().zip(&expected) {
        assert_eq!(bits(&obs(a)), bits(e), "{}", a["name"]);
    }
}

// f(n) = n < 1 ? 0 : n + f(n - 1), a model that calls itself (`Defuns::add_self`)
const RECURSIVE: &str = "([\
    ('fun', ('temp', 0), lt, [], [('param', 0), ('const', 0)], True),\
    ('if_else', ('temp', 0), 0),\
    ('assign', ('temp', 1), ('const', 1)),\
    ('goto', 1),\
    ('label', 0),\
    ('add', ('temp', 2), [('param', 0), ('const', 2)], 1),\
    ('external_fun', ('temp', 3), me, [('temp', 2)]),\
    ('add', ('temp', 4), [('param', 0), ('temp', 3)], 1),\
    ('label', 1),\
    ('join', ('out', 0), ('temp', 0), ('temp', 1), ('temp', 4))\
    ], 5, [1, 0, -1])";

#[test]
fn recursion_matches_the_jit() {
    let d = dir("recursion");
    for opt_level in [0, 2, 3] {
        let opt = symbolica_opt(opt_level, false);
        let mut df = sw::Defuns::new();
        df.add_self("me");
        let mut config = sw::Config::from_name("wasm", opt).unwrap();
        config.set_defuns(df);
        let app = sw::Compiler::with_config(config)
            .translate(RECURSIVE.to_string(), 1)
            .unwrap();
        let module = write_module(&d, &format!("sum{}", opt_level), app.wasm().unwrap());

        let mut df = symjit::Defuns::new();
        df.add_self("me");
        let mut config = symjit::Config::from_name("native", opt).unwrap();
        config.set_defuns(df);
        let jit = symjit::Compiler::with_config(config)
            .translate(RECURSIVE.to_string(), 1)
            .unwrap();
        let inputs: Vec<Vec<f64>> = [0.0, 1.0, 5.0, 100.0, 2.5]
            .iter()
            .map(|n| vec![*n])
            .collect();
        let reference: Vec<Vec<f64>> = inputs
            .iter()
            .map(|p| {
                let mut outs = vec![0.0];
                jit.evaluate(p, &mut outs);
                outs
            })
            .collect();
        assert_eq!(reference[3], vec![5050.0]);
        if let Some(obs) = run(&module, "evaluate", &inputs, json!({})) {
            assert_eq!(bits(&obs), bits(&reference), "opt level {}", opt_level);
        }
    }
}

// the escape count of the Mandelbrot iteration z = z^2 + c (at most 100), a loop whose
// temporaries carry values from one iteration to the next: it needs the direct translator
// (examples/mandelbrot.html)
const ESCAPE: &str = "([\
    ('assign', ('temp', 0), ('const', 0)),\
    ('assign', ('temp', 1), ('const', 0)),\
    ('label', 0),\
    ('mul', ('temp', 2), [('temp', 0), ('temp', 0)], 0),\
    ('add', ('temp', 0), [('temp', 2), ('param', 0)], 0),\
    ('add', ('temp', 1), [('temp', 1), ('const', 1)], 0),\
    ('fun', ('temp', 3), abs, [], [('temp', 0)], False),\
    ('fun', ('temp', 4), lt, [], [('temp', 3), ('const', 2)], True),\
    ('fun', ('temp', 5), lt, [], [('temp', 1), ('const', 3)], True),\
    ('fun', ('temp', 6), and, [], [('temp', 4), ('temp', 5)], True),\
    ('if_else', ('temp', 6), 1),\
    ('goto', 0),\
    ('label', 1),\
    ('assign', ('out', 0), ('temp', 1))\
    ], 7, [0, 1, 2, 100])";

#[test]
fn loops_in_direct_mode() {
    let d = dir("loops");
    let direct = 0x4000;
    let app = sw::Compiler::with_config(
        sw::Config::from_name("wasm", symbolica_opt(2, true) | direct).unwrap(),
    )
    .translate(ESCAPE.to_string(), 1)
    .unwrap();
    let module = write_module(&d, "escape", app.wasm().unwrap());
    let inputs: Vec<Vec<f64>> = [
        [0.0, 0.0],
        [-1.0, 0.0],
        [0.3, 0.5],
        [1.0, 1.0],
        [-0.75, 0.1],
    ]
    .iter()
    .map(|c| c.to_vec())
    .collect();
    let reference: Vec<Vec<f64>> = inputs
        .iter()
        .map(|c| {
            let c = num_complex::Complex::new(c[0], c[1]);
            let (mut z, mut n) = (num_complex::Complex::new(0.0, 0.0), 0);
            while n < 100 {
                z = z * z + c;
                n += 1;
                if z.norm() >= 2.0 {
                    break;
                }
            }
            vec![n as f64, 0.0]
        })
        .collect();
    if let Some(obs) = run(&module, "matrix", &inputs, json!({})) {
        assert_eq!(obs, reference);
    }
}

/// Calls with swapped or equal arguments are not merged by CSE (`Node::hash_call`): the call
/// cache's key was `hash(left) ^ (hash(right) + 1)`, which merged `f(x, y)` with `f(y, x)`
/// whenever both hashes were even, and `f(x, x)` with `f(y, y)` half the time.
#[test]
fn cse_keeps_calls_with_swapped_arguments_apart() {
    const N: usize = 4;
    let mut rows = Vec::new();
    for i in 0..N {
        for j in 0..N {
            let o = 2 * (N * i + j);
            rows.push(format!(
                "('powf', ('out', {}), ('param', {}), ('param', {}), False)",
                o, i, j
            ));
            rows.push(format!(
                "('fun', ('out', {}), atan2, [], [('param', {}), ('param', {})], False)",
                o + 1,
                i,
                j
            ));
        }
    }
    let text = format!("([{}], 0, [])", rows.join(", "));
    let inputs: Vec<Vec<f64>> = vec![vec![2.0, 3.0, 1.5, 0.5], vec![0.75, 5.0, 2.5, 1.25]];
    let want: Vec<Vec<f64>> = inputs
        .iter()
        .map(|p| {
            (0..N)
                .flat_map(|i| (0..N).flat_map(move |j| [p[i].powf(p[j]), p[i].atan2(p[j])]))
                .collect()
        })
        .collect();
    let d = dir("cse_calls");
    for opt_level in [0, 1, 2, 3] {
        let mut app = translate(&text, symbolica_opt(opt_level, false), None);
        let interpreted: Vec<Vec<f64>> = inputs
            .iter()
            .map(|p| {
                let mut outs = vec![0.0; 2 * N * N];
                app.interpret(p, &mut outs);
                outs
            })
            .collect();
        close(&interpreted, &want, 1e-14);
        let module = write_module(&d, &format!("calls{}", opt_level), app.wasm().unwrap());
        for kind in ["evaluate", "matrix"] {
            if let Some(obs) = run(&module, kind, &inputs, json!({})) {
                close(&obs, &want, 1e-14);
            }
        }
    }
}

// js/symjit.mjs's math functions against the crate's interpreter (rust/code.rs), at ordinary and
// special points: within the host's accuracy (JavaScript's Math is not Rust's), NaNs as equal,
// and each complex result scaled by its magnitude
fn agree(got: &[Vec<f64>], want: &[Vec<f64>], names: &[&str], width: usize, pts: &[Vec<f64>]) {
    let mut bad = Vec::new();
    for (k, (g, w)) in got.iter().zip(want).enumerate() {
        for (j, name) in names.iter().enumerate() {
            let (g, w) = (
                &g[j * width..(j + 1) * width],
                &w[j * width..(j + 1) * width],
            );
            let scale = w.iter().fold(
                0.0f64,
                |m, x| if x.is_finite() { m.max(x.abs()) } else { m },
            );
            // num_complex's inverse functions cancel at large |z| (sqrt(1 - z^2) + iz), which
            // turns the last bit of the host's hypot and log into ~1e-11
            let rtol = if width == 2 && name.starts_with("arc") {
                1e-9
            } else {
                1e-13
            };
            let same = g.iter().zip(w).all(|(a, b)| {
                (a.is_nan() && b.is_nan())
                    || a == b
                    || (a - b).abs() <= rtol * scale.max(a.abs().min(b.abs()))
            });
            if !same {
                bad.push(format!(
                    "{name}{:?}: module {g:?}, interpreter {w:?}",
                    pts[k]
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} differences:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn math_functions_match_the_interpreter() {
    let d = dir("math");
    const REAL: [&str; 38] = [
        "sin", "cos", "tan", "csc", "sec", "cot", "sinc", "sinh", "cosh", "tanh", "csch", "sech",
        "coth", "arcsin", "arccos", "arctan", "arcsinh", "arccosh", "arctanh", "cbrt", "exp", "ln",
        "log", "expm1", "log1p", "exp2", "log2", "erf", "erfc", "gamma", "loggamma", "Si", "Ci",
        "Shi", "Chi", "arg", "power", "atan2",
    ];
    let xs = [
        0.0,
        -0.0,
        0.5,
        -0.5,
        1.0,
        -1.0,
        2.0,
        -2.5,
        3.0,
        7.25,
        10.0,
        30.0,
        -40.0,
        100.0,
        170.5,
        800.0,
        -800.0,
        1e-310,
        1e9,
        2e9,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    let x = sw::var("x");
    let y = sw::var("y");
    let obs: Vec<sw::Expr> = REAL
        .iter()
        .map(|f| match *f {
            "power" | "atan2" => sw::Expr::binary(f, &x, &y),
            f => sw::Expr::unary(f, &x),
        })
        .collect();
    let mut app = sw::Compiler::with_config(config(0))
        .compile(&[x.clone(), y.clone()], &obs)
        .unwrap();
    let module = write_module(&d, "real", app.wasm().unwrap());
    let pts: Vec<Vec<f64>> = xs.iter().map(|x| vec![*x, 0.5 - *x / 4.0]).collect();
    let want = interpret(&mut app, &pts);
    if let Some(got) = run(&module, "call", &pts, json!({})) {
        agree(&got, &want, &REAL, 1, &pts);
    }

    // complex: a Symbolica model, each function of the first input (power: of both)
    const COMPLEX: [&str; 32] = [
        "sin", "cos", "tan", "csc", "sec", "cot", "sinc", "sinh", "cosh", "tanh", "csch", "sech",
        "coth", "arcsin", "arccos", "arctan", "arcsinh", "arccosh", "arctanh", "sqrt", "cbrt",
        "exp", "ln", "log", "arg", "power", "sin", "exp", "sqrt", "power", "expm1", "log1p",
    ];
    let rows: Vec<String> = COMPLEX
        .iter()
        .enumerate()
        .map(|(k, f)| {
            let args = if *f == "power" {
                "[('param', 0), ('param', 1)]"
            } else {
                "[('param', 0)]"
            };
            format!("('fun', ('out', {k}), {f}, [], {args}, False)")
        })
        .collect();
    let text = format!("([{}], 0, [])", rows.join(", "));
    let opt = symbolica_opt(0, true);
    let mut app = translate(&text, opt, None);
    let module = write_module(&d, "complex", app.wasm().unwrap());
    let zs: [(f64, f64); 25] = [
        (0.0, 0.0),
        (-0.0, 0.0),
        (1.0, 0.0),
        (-1.0, 0.0),
        (0.0, 1.0),
        (0.0, -1.0),
        (0.5, 0.25),
        (-2.0, 3.0),
        (3.0, -2.0),
        (400.0, 1.0),
        (1.0, 400.0),
        (-800.0, 0.5),
        (0.5, -800.0),
        (30.0, 30.0),
        (1e-300, 1e-300),
        (1e200, 1e200),
        (f64::INFINITY, 0.0),
        (0.0, f64::INFINITY),
        (f64::NEG_INFINITY, 1.0),
        (f64::NAN, 0.0),
        (-4.0, 0.0),
        (0.0, -0.0),
        // expm1 and log1p near 0 and -1
        (1e-10, 2e-10),
        (0.25, -0.375),
        (-1.0, 1e-8),
    ];
    // exponents: 0, -1, 2 + i, 0.5, and the point itself
    let ws = [(0.0, 0.0), (-1.0, 0.0), (2.0, 1.0), (0.5, 0.0), (-0.5, 2.0)];
    let mut pts = Vec::new();
    for (k, z) in zs.iter().enumerate() {
        let w = ws[k % ws.len()];
        // three complex inputs (`translate` declares 3); the third is unused
        pts.push(vec![z.0, z.1, w.0, w.1, 0.0, 0.0]);
    }
    let want: Vec<Vec<f64>> = pts
        .iter()
        .map(|p| {
            let mut outs = vec![0.0; 2 * COMPLEX.len()];
            app.interpret(p, &mut outs);
            outs
        })
        .collect();
    if let Some(got) = run(&module, "evaluate", &pts, json!({})) {
        agree(&got, &want, &COMPLEX, 2, &pts);
        // 0^0 = 1 and 0^-1 is infinite (it was 0 for every exponent)
        let (zero_zero, zero_minus_one) = (&got[0], &got[1]);
        let p = 2 * 25;
        assert_eq!(&zero_zero[p..p + 2], &[1.0, 0.0]);
        assert!(
            zero_minus_one[p].is_infinite(),
            "{:?}",
            &zero_minus_one[p..p + 2]
        );
        // tanh(400 + i) = 1 (it was NaN)
        assert_eq!(got[9][2 * 9], 1.0);
    }
}

// Symbolica instructions calling sliced functions: out0 = f(p0, p1, p2) + p0, out1 = g(p1)
const SLICED: &str = "([\
    ('external_fun', ('temp', 0), f, [('param', 0), ('param', 1), ('param', 2)]),\
    ('external_fun', ('temp', 1), g, [('param', 1)]),\
    ('add', ('out', 0), [('temp', 0), ('param', 0)], 0),\
    ('assign', ('out', 1), ('temp', 1))\
    ], 2, [])";

fn sliced_defuns(complex: bool) -> sw::Defuns {
    let mut df = sw::Defuns::new();
    if complex {
        type C = sw::Complex<f64>;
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
    df
}

#[test]
fn sliced_functions_run_in_the_interpreter() {
    for complex in [false, true] {
        for opt_level in [0, 2] {
            let opt = symbolica_opt(opt_level, complex);
            let mut config = sw::Config::from_name("bytecode", opt).unwrap();
            config.set_defuns(sliced_defuns(complex));
            let mut app = sw::Compiler::with_config(config)
                .translate(SLICED.to_string(), 3)
                .unwrap();
            for p in POINTS.iter() {
                if complex {
                    let z: Vec<sw::Complex<f64>> = p
                        .iter()
                        .map(|x| sw::Complex::new(*x + 0.5, *x * 0.25 - 1.0))
                        .collect();
                    let input: Vec<f64> = z.iter().flat_map(|z| [z.re, z.im]).collect();
                    let mut outs = vec![0.0; 4];
                    app.interpret(&input, &mut outs);
                    let f = z[0] * z[1] + z[2] + z[0];
                    let g = z[1] * z[1] + sw::Complex::new(1.0, -1.0);
                    assert_eq!(outs, vec![f.re, f.im, g.re, g.im], "complex at {:?}", p);
                } else {
                    let mut outs = vec![0.0; 2];
                    app.interpret(p, &mut outs);
                    let want = vec![p[0] * p[1] + p[2] + p[0], p[1] * p[1] + 1.0];
                    assert_eq!(outs, want, "real at {:?}", p);
                }
            }
        }
    }

    // a module calling a closure needs the compiler built for WebAssembly
    let mut config = sw::Config::from_name("wasm", symbolica_opt(2, false)).unwrap();
    config.set_defuns(sliced_defuns(false));
    match sw::Compiler::with_config(config).translate(SLICED.to_string(), 3) {
        Ok(_) => panic!("a native build made a module calling a closure"),
        Err(e) => assert!(e.to_string().contains("built for WebAssembly"), "{e}"),
    }

    // operators are refused; the names of math functions are not (they shadow them)
    let mut df = sw::Defuns::new();
    assert!(df
        .add_sliced_func("abs", Box::new(|a: &[f64]| a[0]))
        .is_err());
    for name in ["erf", "sin"] {
        assert!(df.add_sliced_func(name, Box::new(|a: &[f64]| a[0])).is_ok());
    }
}

/// The compiler built for WebAssembly (tests/sliced: the crate plus Rust closures) makes
/// modules calling the closures; they run in its memory (js/symjit.mjs links them) and agree
/// with the interpreter bit for bit.
#[test]
fn sliced_functions_run_in_webassembly() {
    if !have("node") {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wasm32-sliced");
    let out = Command::new(env!("CARGO"))
        .args([
            "build",
            "--release",
            "--offline",
            "--target",
            "wasm32-unknown-unknown",
            "--manifest-path",
        ])
        .arg(root.join("tests/sliced/Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("wasm32-unknown-unknown") && err.contains("not installed") {
            eprintln!("skipped: the wasm32-unknown-unknown target is not installed");
            return;
        }
        panic!("{}", err);
    }
    let compiler = target.join("wasm32-unknown-unknown/release/symjit_wasm_sliced_test.wasm");

    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for complex in [false, true] {
        for opt_level in [0, 2, 3] {
            let opt = symbolica_opt(opt_level, complex);
            let inputs: Vec<Vec<f64>> = POINTS
                .iter()
                .map(|p| {
                    if complex {
                        p.iter().flat_map(|x| [*x + 0.5, *x * 0.25 - 1.0]).collect()
                    } else {
                        p.to_vec()
                    }
                })
                .collect();
            let mut config = sw::Config::from_name("bytecode", opt).unwrap();
            config.set_defuns(sliced_defuns(complex));
            let mut app = sw::Compiler::with_config(config)
                .translate(SLICED.to_string(), 3)
                .unwrap();
            let want: Vec<Vec<f64>> = inputs
                .iter()
                .map(|x| {
                    let mut outs = vec![0.0; if complex { 4 } else { 2 }];
                    app.interpret(x, &mut outs);
                    outs
                })
                .collect();
            expected.push(want);
            cases.push(json!({
                "name": format!("{}-O{}", if complex { "complex" } else { "real" }, opt_level),
                "complex": complex, "opt": opt, "points": points(&inputs)
            }));
        }
    }

    let mut child = Command::new("node")
        .arg(root.join("tests/sliced_test.mjs"))
        .arg(&compiler)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            json!({"text": SLICED, "cases": cases})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["errors"], json!([]));
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), expected.len());
    for (a, e) in results.iter().zip(&expected) {
        assert_eq!(bits(&obs(a)), bits(e), "{}", a["name"]);
    }
}

/****************************** shadowing ******************************/

// symjit 2.29.5's tests/user_function_shadowing.rs: a user function shadows the built-in
// function of the same name on every route; operators cannot be redefined; `log` is natural
// through the Composer and decimal in models.

fn shadow_config(complex: bool, direct: bool, df: sw::Defuns) -> sw::Config {
    let mut config = sw::Config::from_name("wasm", symbolica_opt(2, complex)).unwrap();
    config.set_direct(direct);
    config.set_defuns(df);
    config
}

/// out0 = name(p0), or name(p0, p1), through `append_fun` or `append_external_fun`.
fn shadow_call(
    config: sw::Config,
    name: &str,
    binary: bool,
    external: bool,
) -> anyhow::Result<sw::Application> {
    use sw::Composer;
    let mut t = sw::Translator::new(config);
    t.set_num_params(2);
    let args: &[sw::Slot] = if binary {
        &[sw::Slot::Param(0), sw::Slot::Param(1)]
    } else {
        &[sw::Slot::Param(0)]
    };
    if external {
        t.append_external_fun(&sw::Slot::Out(0), name, args)?;
    } else {
        t.append_fun(&sw::Slot::Out(0), name, args, false)?;
    }
    t.compile()
}

const SHADOW_ROUTES: [(bool, bool); 4] =
    [(false, false), (false, true), (true, false), (true, true)];

#[test]
fn user_functions_shadow_builtins_in_modules() {
    let d = dir("shadowing");
    let mut requests = Vec::new();
    let mut want = Vec::new();
    let host = json!({"erf": "(x) => 100 + x", "atan2": "(x, y) => 1000 * x + y",
                      "cplx_exp": "(re, im) => [re + 1, im - 1]", "my_fun": "(x) => -x"});
    for (direct, external) in SHADOW_ROUTES {
        for (name, binary, complex, p, w) in [
            ("erf", false, false, vec![0.5, 0.0], vec![100.5]),
            ("atan2", true, false, vec![2.0, 3.0], vec![2003.0]),
            ("my_fun", false, false, vec![0.5, 0.0], vec![-0.5]),
            (
                "exp",
                false,
                true,
                vec![0.5, 0.25, 0.0, 0.0],
                vec![1.5, -0.75],
            ),
        ] {
            let mut df = sw::Defuns::new();
            if complex {
                df.add_unary_complex(name).unwrap();
            } else {
                df.add_func(name, if binary { 2 } else { 1 }).unwrap();
            }
            let app = shadow_call(shadow_config(complex, direct, df), name, binary, external)
                .unwrap_or_else(|e| panic!("{name}, direct = {direct}: {e}"));
            let tag = format!("{name}-{direct}-{external}");
            let module = write_module(&d, &tag, app.wasm().unwrap());
            requests.push(json!({"module": module, "kind": "evaluate",
                                 "points": points(&[p]), "host": host}));
            want.push((tag, vec![w]));
        }
    }

    // the power rewrites (x^2 -> square, x^(1/3) -> cbrt) are skipped for the user's `power`
    for direct in [false, true] {
        use sw::Composer;
        let mut df = sw::Defuns::new();
        df.add_func("power", 2).unwrap();
        let mut t = sw::Translator::new(shadow_config(false, direct, df));
        t.set_num_params(1);
        let two = t.append_constant(sw::Complex::new(2.0, 0.0)).unwrap();
        t.append_powf(
            &sw::Slot::Out(0),
            &sw::Slot::Param(0),
            &sw::Slot::Const(two),
            false,
        )
        .unwrap();
        let app = t.compile().unwrap();
        let tag = format!("power-{direct}");
        let module = write_module(&d, &tag, app.wasm().unwrap());
        requests.push(
            json!({"module": module, "kind": "evaluate", "points": points(&[vec![5.0]]),
                             "host": {"power": "(x, y) => 1000 * x + y"}}),
        );
        want.push((tag, vec![vec![5002.0]]));
    }

    // the host must supply a user function named like a math function
    let mut df = sw::Defuns::new();
    df.add_func("erf", 1).unwrap();
    let app = shadow_call(shadow_config(false, false, df), "erf", false, false).unwrap();
    let module = write_module(&d, "erf-missing", app.wasm().unwrap());
    requests
        .push(json!({"module": module, "kind": "evaluate", "points": points(&[vec![0.5, 0.0]])}));

    let Some(answer) = node(requests) else {
        return;
    };
    for (a, (tag, w)) in answer.iter().zip(&want) {
        assert_eq!(&obs(a), w, "{tag}");
    }
    let e = answer.last().unwrap()["error"].as_str().unwrap();
    assert!(e.contains("no host implementation for: erf"), "{e}");
}

#[test]
fn sliced_functions_shadow_builtins_in_the_interpreter() {
    // `fun` is Symbolica's built-in function (prefixed `symbolica_` by the parser), and
    // `external_fun` a user function; both reach the user's `tan`, and a user function named
    // `symbolica_sin` (underscores in a name) is not taken for the built-in `sin`
    let text = "([\
        ('fun', ('out', 0), tan, [], [('param', 0)], False),\
        ('external_fun', ('out', 1), tan, [('param', 0)]),\
        ('external_fun', ('out', 2), symbolica_sin, [('param', 0)])\
        ], 0, [])";
    for direct in [false, true] {
        let mut df = sw::Defuns::new();
        df.add_sliced_func("tan", Box::new(|a: &[f64]| 10.0 * a[0]))
            .unwrap();
        df.add_sliced_func("symbolica_sin", Box::new(|a: &[f64]| -a[0]))
            .unwrap();
        let mut config = sw::Config::from_name("bytecode", symbolica_opt(2, false)).unwrap();
        config.set_direct(direct);
        config.set_defuns(df);
        let mut app = sw::Compiler::with_config(config)
            .translate(text.to_string(), 1)
            .unwrap();
        let mut outs = [f64::NAN; 3];
        app.interpret(&[0.5], &mut outs);
        assert_eq!(outs, [5.0, 5.0, -0.5], "direct = {direct}");
    }
}

#[test]
fn operators_cannot_be_redefined() {
    // declaring one is an error (in symjit, also calling a user function named like one)
    let mut df = sw::Defuns::new();
    assert!(df.add_func("floor", 1).is_err());
    assert!(df.add_func("min", 2).is_err());
    assert!(df.add_unary_complex("abs").is_err());
    assert!(df
        .add_sliced_func("abs", Box::new(|a: &[f64]| a[0]))
        .is_err());
    // and a call of an operator is the operator
    for direct in [false, true] {
        assert!(shadow_call(
            shadow_config(false, direct, sw::Defuns::new()),
            "floor",
            false,
            false
        )
        .is_ok());
    }
}

#[test]
fn log_is_natural_through_the_composer() {
    let d = dir("composer-log");
    let x = 7.5f64;
    let z = sw::Complex::new(x, 0.75);
    let mut requests = Vec::new();
    let mut want = Vec::new();
    for (direct, external) in SHADOW_ROUTES {
        for (name, w, wz) in [
            ("log", x.ln(), z.ln()),
            ("ln", x.ln(), z.ln()),
            ("log10", x.log10(), z.log10()),
        ] {
            for complex in [false, true] {
                let app = shadow_call(
                    shadow_config(complex, direct, sw::Defuns::new()),
                    name,
                    false,
                    external,
                )
                .unwrap();
                let tag = format!("{name}-{complex}-{direct}-{external}");
                let module = write_module(&d, &tag, app.wasm().unwrap());
                let (p, w) = if complex {
                    (vec![z.re, z.im, 0.0, 0.0], vec![wz.re, wz.im])
                } else {
                    (vec![x, 0.0], vec![w])
                };
                requests
                    .push(json!({"module": module, "kind": "evaluate", "points": points(&[p])}));
                want.push((tag, vec![w]));
            }
        }
        // a user function named `log` is the user's
        let mut df = sw::Defuns::new();
        df.add_func("log", 1).unwrap();
        let app = shadow_call(shadow_config(false, direct, df), "log", false, external).unwrap();
        let tag = format!("user-log-{direct}-{external}");
        let module = write_module(&d, &tag, app.wasm().unwrap());
        requests.push(
            json!({"module": module, "kind": "evaluate", "points": points(&[vec![x, 0.0]]),
                             "host": {"log": "(x) => 100 + x"}}),
        );
        want.push((tag, vec![vec![107.5]]));
    }
    // Symbolica's text: `log` is natural
    let app = translate(
        "([('fun', ('out', 0), log, [], [('param', 0)], False)], 0, [])",
        symbolica_opt(2, false),
        None,
    );
    let module = write_module(&d, "symbolica-log", app.wasm().unwrap());
    requests.push(
        json!({"module": module, "kind": "evaluate", "points": points(&[vec![x, 0.0, 0.0]])}),
    );
    want.push(("symbolica-log".to_string(), vec![vec![x.ln()]]));

    // a model's real `log` (SymPy's printer, CellML) stays decimal; `Expr::log10` is decimal
    let v = sw::Expr::var("x");
    let app = sw::Compiler::with_config(config(2))
        .compile(
            std::slice::from_ref(&v),
            &[v.log10(), sw::Expr::unary("log", &v), v.ln()],
        )
        .unwrap();
    let module = write_module(&d, "expr-log", app.wasm().unwrap());
    requests.push(json!({"module": module, "kind": "call", "points": points(&[vec![x]])}));
    want.push((
        "expr-log".to_string(),
        vec![vec![x.log10(), x.log10(), x.ln()]],
    ));

    let Some(answer) = node(requests) else {
        return;
    };
    for (a, (tag, w)) in answer.iter().zip(&want) {
        let got = obs(a);
        let same = got
            .iter()
            .flatten()
            .zip(w.iter().flatten())
            .all(|(g, w)| (g - w).abs() <= 1e-15 * w.abs());
        assert!(same, "{tag}: {got:?} != {w:?}");
    }
}

/****************************** applets ******************************/

// The models of symjit's tests/funcs.rs, in both crates: f(x, y) = x y (an applet), g(x, y) =
// f(x, x) + y (an applet calling f), and a model calling both:
//   t0 = f(p0, 7 - 2i), t1 = g(t0, p1), out0 = t0 + t1
macro_rules! applet_models {
    ($c:ident, $config:expr) => {{
        use $c::Composer;
        let config: $c::Config = $config;

        let mut t = $c::Translator::new(config.clone());
        t.set_num_params(2);
        t.append_mul(
            &$c::Slot::Out(0),
            &[$c::Slot::Param(0), $c::Slot::Param(1)],
            0,
        )
        .unwrap();
        let f = t.compile().unwrap().seal().unwrap();

        let mut df = $c::Defuns::new();
        df.add_applet("f", f.clone());
        let mut c = config.clone();
        c.set_defuns(df);
        let mut t = $c::Translator::new(c);
        t.set_num_params(2);
        t.append_fun(
            &$c::Slot::Temp(0),
            "f",
            &[$c::Slot::Param(0), $c::Slot::Param(0)],
            false,
        )
        .unwrap();
        t.append_add(
            &$c::Slot::Out(0),
            &[$c::Slot::Temp(0), $c::Slot::Param(1)],
            0,
        )
        .unwrap();
        let g = t.compile().unwrap().seal().unwrap();

        let mut df = $c::Defuns::new();
        df.add_applet("f", f);
        df.add_applet("g", g);
        let mut c = config;
        c.set_defuns(df);
        let mut t = $c::Translator::new(c);
        t.set_num_params(2);
        let k = t.append_constant($c::Complex::new(7.0, -2.0)).unwrap();
        t.append_fun(
            &$c::Slot::Temp(0),
            "f",
            &[$c::Slot::Param(0), $c::Slot::Const(k)],
            false,
        )
        .unwrap();
        t.append_fun(
            &$c::Slot::Temp(1),
            "g",
            &[$c::Slot::Temp(0), $c::Slot::Param(1)],
            false,
        )
        .unwrap();
        t.append_add(
            &$c::Slot::Out(0),
            &[$c::Slot::Temp(0), $c::Slot::Temp(1)],
            0,
        )
        .unwrap();
        t.compile().unwrap()
    }};
}

fn applet_inputs(complex: bool) -> Vec<Vec<f64>> {
    POINTS
        .iter()
        .map(|p| {
            if complex {
                vec![p[0], p[1], p[2], -p[0]]
            } else {
                vec![p[0], p[1]]
            }
        })
        .collect()
}

#[test]
fn applets_match_the_jit() {
    let d = dir("applets");
    let mut requests = Vec::new();
    let mut want = Vec::new();
    for complex in [false, true] {
        for direct in [false, true] {
            for opt_level in [0, 2, 3] {
                let opt = symbolica_opt(opt_level, complex);
                let tag = format!("c{}-d{}-o{}", complex as u8, direct as u8, opt_level);

                let mut config = symjit::Config::from_name("native", opt).unwrap();
                config.set_direct(direct);
                let jit = applet_models!(symjit, config);
                let inputs = applet_inputs(complex);
                let reference: Vec<Vec<f64>> = inputs
                    .iter()
                    .map(|p| {
                        if complex {
                            let args = [
                                symjit::Complex::new(p[0], p[1]),
                                symjit::Complex::new(p[2], p[3]),
                            ];
                            let mut outs = [symjit::Complex::new(0.0, 0.0)];
                            jit.evaluate(&args, &mut outs);
                            vec![outs[0].re, outs[0].im]
                        } else {
                            let mut outs = [0.0];
                            jit.evaluate(p, &mut outs);
                            outs.to_vec()
                        }
                    })
                    .collect();

                // the module, and the interpreter (a bytecode model calling the same applets)
                let applet_config = {
                    let mut c = sw::Config::from_name("wasm", opt).unwrap();
                    c.set_direct(direct);
                    c
                };
                let app = applet_models!(sw, applet_config);
                let mut bytecode = {
                    let mut c = sw::Config::from_name("bytecode", opt).unwrap();
                    c.set_direct(direct);
                    c.set_defuns((*app.config.df.clone().unwrap()).clone());
                    let mut t = sw::Translator::new(c);
                    use sw::Composer;
                    t.set_num_params(2);
                    let k = t.append_constant(sw::Complex::new(7.0, -2.0)).unwrap();
                    t.append_fun(
                        &sw::Slot::Temp(0),
                        "f",
                        &[sw::Slot::Param(0), sw::Slot::Const(k)],
                        false,
                    )
                    .unwrap();
                    t.append_fun(
                        &sw::Slot::Temp(1),
                        "g",
                        &[sw::Slot::Temp(0), sw::Slot::Param(1)],
                        false,
                    )
                    .unwrap();
                    t.append_add(
                        &sw::Slot::Out(0),
                        &[sw::Slot::Temp(0), sw::Slot::Temp(1)],
                        0,
                    )
                    .unwrap();
                    t.compile().unwrap()
                };
                let interpreted: Vec<Vec<f64>> = inputs
                    .iter()
                    .map(|p| {
                        let mut outs = vec![0.0; if complex { 2 } else { 1 }];
                        bytecode.interpret(p, &mut outs);
                        outs
                    })
                    .collect();
                assert_eq!(bits(&interpreted), bits(&reference), "interpreter {tag}");

                // the module: f once, though both the model and g call it
                let wasm = app.wasm().unwrap();
                let module = write_module(&d, &tag, wasm);
                requests.push(json!({"module": module, "kind": "evaluate",
                                     "points": points(&inputs)}));
                want.push((tag, reference));
            }
        }
    }
    let Some(answer) = node(requests) else {
        return;
    };
    for (a, (tag, w)) in answer.iter().zip(&want) {
        assert_eq!(bits(&obs(a)), bits(w), "module {tag}");
    }
}

#[test]
fn applets_import_the_user_functions() {
    use sw::Composer;
    let d = dir("applet-imports");
    let config = sw::Config::from_name("wasm", symbolica_opt(2, false)).unwrap();

    // h(x) = sq(x) + 1, sq the host's
    let mut df = sw::Defuns::new();
    df.add_unary("sq").unwrap();
    let mut c = config.clone();
    c.set_defuns(df);
    let mut t = sw::Translator::new(c);
    t.set_num_params(1);
    let one = t.append_constant(sw::Complex::new(1.0, 0.0)).unwrap();
    t.append_external_fun(&sw::Slot::Temp(0), "sq", &[sw::Slot::Param(0)])
        .unwrap();
    t.append_add(
        &sw::Slot::Out(0),
        &[sw::Slot::Temp(0), sw::Slot::Const(one)],
        0,
    )
    .unwrap();
    let h = t.compile().unwrap().seal().unwrap();

    // out0 = h(p0) * p1
    let mut df = sw::Defuns::new();
    df.add_applet("h", h);
    let mut c = config;
    c.set_defuns(df);
    let mut t = sw::Translator::new(c);
    t.set_num_params(2);
    t.append_fun(&sw::Slot::Temp(0), "h", &[sw::Slot::Param(0)], false)
        .unwrap();
    t.append_mul(
        &sw::Slot::Out(0),
        &[sw::Slot::Temp(0), sw::Slot::Param(1)],
        0,
    )
    .unwrap();
    let app = t.compile().unwrap();
    let module = write_module(&d, "imports", app.wasm().unwrap());
    let inputs = applet_inputs(false);
    let reference: Vec<Vec<f64>> = inputs
        .iter()
        .map(|p| vec![(p[0] * p[0] + 1.0) * p[1]])
        .collect();
    let Some(answer) = node(vec![
        json!({"module": module, "kind": "evaluate", "points": points(&inputs),
               "host": {"sq": "(x) => x * x"}}),
        json!({"module": module, "kind": "evaluate", "points": points(&inputs)}),
    ]) else {
        return;
    };
    assert_eq!(bits(&obs(&answer[0])), bits(&reference));
    // the applet's import is the module's: the host must supply it
    let e = answer[1]["error"].as_str().unwrap();
    assert!(e.contains("no host implementation for: sq"), "{e}");
}

#[test]
fn applets_take_many_arguments() {
    // a chain of 1000 additions overflows the test thread's stack in a debug build (the
    // compiler's recursion, with or without applets)
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(many_arguments)
        .unwrap()
        .join()
        .unwrap();
}

fn many_arguments() {
    use sw::Composer;
    let d = dir("applet-arguments");
    let n = 1000;
    let mut config = sw::Config::from_name("wasm", symbolica_opt(2, false)).unwrap();
    config.set_num_args(n as u32);

    // the sum of its n arguments
    let mut t = sw::Translator::new(config.clone());
    t.set_num_params(n);
    let zero = t.append_constant(sw::Complex::new(0.0, 0.0)).unwrap();
    t.append_assign(&sw::Slot::Temp(0), &sw::Slot::Const(zero))
        .unwrap();
    for i in 0..n {
        t.append_add(
            &sw::Slot::Temp(i + 1),
            &[sw::Slot::Temp(i), sw::Slot::Param(i)],
            0,
        )
        .unwrap();
    }
    t.append_assign(&sw::Slot::Out(0), &sw::Slot::Temp(n))
        .unwrap();
    let sum = t.compile().unwrap().seal().unwrap();

    // out0 = sum(0², 1², ..., (n-1)²)
    let mut df = sw::Defuns::new();
    df.add_applet("sum", sum);
    let mut c = config;
    c.set_defuns(df);
    let mut t = sw::Translator::new(c);
    t.set_num_params(0);
    let mut args = Vec::new();
    for i in 0..n {
        let k = t
            .append_constant(sw::Complex::new((i * i) as f64, 0.0))
            .unwrap();
        t.append_assign(&sw::Slot::Temp(i), &sw::Slot::Const(k))
            .unwrap();
        args.push(sw::Slot::Temp(i));
    }
    t.append_fun(&sw::Slot::Out(0), "sum", &args, false)
        .unwrap();
    let app = t.compile().unwrap();
    let want = (n * (n - 1) * (2 * n - 1) / 6) as f64;
    let module = write_module(&d, "many", app.wasm().unwrap());
    if let Some(obs) = run(&module, "evaluate", &[vec![]], json!({})) {
        assert_eq!(obs, vec![vec![want]]);
    }
}

#[test]
fn applets_are_checked() {
    use sw::Composer;
    let seal = |complex: bool, outs: usize| {
        let config = sw::Config::from_name("wasm", symbolica_opt(2, complex)).unwrap();
        let mut t = sw::Translator::new(config);
        t.set_num_params(1);
        for k in 0..outs {
            t.append_assign(&sw::Slot::Out(k), &sw::Slot::Param(0))
                .unwrap();
        }
        t.compile().unwrap().seal().unwrap()
    };
    let call = |complex: bool, applet: sw::Applet| {
        let mut df = sw::Defuns::new();
        df.add_applet("a", applet);
        let mut config = sw::Config::from_name("wasm", symbolica_opt(2, complex)).unwrap();
        config.set_defuns(df);
        let mut t = sw::Translator::new(config);
        t.set_num_params(1);
        t.append_fun(&sw::Slot::Out(0), "a", &[sw::Slot::Param(0)], false)
            .unwrap();
        t.compile()
    };
    assert!(call(false, seal(false, 1)).is_ok());
    assert!(call(true, seal(true, 1)).is_ok());
    for (complex, applet, msg) in [
        (false, seal(true, 1), "is complex, whereas"),
        (true, seal(false, 1), "is real, whereas"),
        (false, seal(false, 2), "only one output"),
    ] {
        match call(complex, applet) {
            Ok(_) => panic!("{msg}: compiled"),
            Err(e) => assert!(e.to_string().contains(msg), "{e}"),
        }
    }
}

#[test]
fn recursive_applets_match_the_jit() {
    // an applet that calls itself (`add_self`), called by a model: out0 = sum(p0) + p1
    let d = dir("applet-recursion");
    let opt = symbolica_opt(2, false);

    let mut df = sw::Defuns::new();
    df.add_self("me");
    let mut config = sw::Config::from_name("wasm", opt).unwrap();
    config.set_defuns(df);
    let sum = sw::Compiler::with_config(config)
        .translate(RECURSIVE.to_string(), 1)
        .unwrap()
        .seal()
        .unwrap();
    let mut df = sw::Defuns::new();
    df.add_applet("sum", sum);
    let mut config = sw::Config::from_name("wasm", opt).unwrap();
    config.set_defuns(df);
    let mut t = sw::Translator::new(config);
    use sw::Composer;
    t.set_num_params(2);
    t.append_fun(&sw::Slot::Temp(0), "sum", &[sw::Slot::Param(0)], false)
        .unwrap();
    t.append_add(
        &sw::Slot::Out(0),
        &[sw::Slot::Temp(0), sw::Slot::Param(1)],
        0,
    )
    .unwrap();
    let app = t.compile().unwrap();
    let module = write_module(&d, "sum", app.wasm().unwrap());

    let mut df = symjit::Defuns::new();
    df.add_self("me");
    let mut config = symjit::Config::from_name("native", opt).unwrap();
    config.set_defuns(df);
    let sum = symjit::Compiler::with_config(config)
        .translate(RECURSIVE.to_string(), 1)
        .unwrap()
        .seal()
        .unwrap();
    let mut df = symjit::Defuns::new();
    df.add_applet("sum", sum);
    let mut config = symjit::Config::from_name("native", opt).unwrap();
    config.set_defuns(df);
    let mut t = symjit::Translator::new(config);
    use symjit::Composer as _;
    t.set_num_params(2);
    t.append_fun(
        &symjit::Slot::Temp(0),
        "sum",
        &[symjit::Slot::Param(0)],
        false,
    )
    .unwrap();
    t.append_add(
        &symjit::Slot::Out(0),
        &[symjit::Slot::Temp(0), symjit::Slot::Param(1)],
        0,
    )
    .unwrap();
    let jit = t.compile().unwrap();

    let inputs: Vec<Vec<f64>> = [0.0, 1.0, 5.0, 100.0, 2.5]
        .iter()
        .map(|n| vec![*n, 0.5])
        .collect();
    let reference: Vec<Vec<f64>> = inputs
        .iter()
        .map(|p| {
            let mut outs = vec![0.0];
            jit.evaluate(p, &mut outs);
            outs
        })
        .collect();
    assert_eq!(reference[3], vec![5050.5]);
    if let Some(obs) = run(&module, "evaluate", &inputs, json!({})) {
        assert_eq!(bits(&obs), bits(&reference));
    }
}
