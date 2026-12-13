//! Saved applications (sjb version 5, JSON format 2) record the library that wrote them and the
//! kind of every function they call; loading checks the calls against the configuration's
//! functions, here and in symjit. A native save that calls a sliced function (Symbolica's
//! functions: arguments in memory) cannot run as a module, which imports unary and binary
//! functions only: before, it loaded and computed wrong values.
use symjit::Composer as _;
use symjit_wasm as sw;
use symjit_wasm::Composer as _;
use symjit_wasm::Storage as _;

fn jit_config(defuns: Option<symjit::Defuns>) -> symjit::Config {
    let mut config = symjit::Config::new(symjit::CompilerType::Native, 0).unwrap();
    if let Some(d) = defuns {
        config.set_defuns(d);
    }
    config
}

fn sliced() -> symjit::Defuns {
    let mut d = symjit::Defuns::new();
    d.add_sliced_func::<f64>("f", Box::new(Box::new(|a: &[f64]| 10.0 * a[0] + a[1])))
        .unwrap();
    d
}

fn wasm_config(binary_f: bool) -> sw::Config {
    let mut config = sw::Config::new(sw::CompilerType::Wasm, 0).unwrap();
    if binary_f {
        let mut d = sw::Defuns::new();
        d.add_binary("f").unwrap();
        config.set_defuns(d);
    }
    config
}

/// symjit's save of out0 = f(p0, p1) + erf(p0) with a sliced `f`
fn native_save() -> Vec<u8> {
    let mut t = symjit::Translator::new(jit_config(Some(sliced())));
    t.set_num_params(2);
    t.append_fun(
        &symjit::Slot::Temp(0),
        "f",
        &[symjit::Slot::Param(0), symjit::Slot::Param(1)],
        false,
    )
    .unwrap();
    t.append_fun(
        &symjit::Slot::Temp(1),
        "erf",
        &[symjit::Slot::Param(0)],
        false,
    )
    .unwrap();
    t.append_add(
        &symjit::Slot::Out(0),
        &[symjit::Slot::Temp(0), symjit::Slot::Temp(1)],
        0,
    )
    .unwrap();
    let app = t.compile().unwrap();
    let mut bytes = Vec::new();
    symjit::Storage::save(&app, &mut bytes).unwrap();
    bytes
}

/// this crate's save of the same program with a binary (imported) `f`
fn wasm_save() -> Vec<u8> {
    let mut t = sw::Translator::new(wasm_config(true));
    t.set_num_params(2);
    t.append_fun(
        &sw::Slot::Temp(0),
        "f",
        &[sw::Slot::Param(0), sw::Slot::Param(1)],
        false,
    )
    .unwrap();
    t.append_fun(&sw::Slot::Temp(1), "erf", &[sw::Slot::Param(0)], false)
        .unwrap();
    t.append_add(
        &sw::Slot::Out(0),
        &[sw::Slot::Temp(0), sw::Slot::Temp(1)],
        0,
    )
    .unwrap();
    let app = t.compile().unwrap();
    let mut bytes = Vec::new();
    app.save(&mut bytes).unwrap();
    bytes
}

fn err<T>(r: anyhow::Result<T>) -> String {
    match r {
        Ok(_) => panic!("loaded"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn the_file_names_its_producer() {
    let (version, producer) = sw::Application::sjb_producer(&mut &wasm_save()[..]).unwrap();
    assert_eq!(version, 5);
    assert_eq!(
        producer,
        format!("symjit-wasm {}", env!("CARGO_PKG_VERSION"))
    );
    let (_, producer) = symjit::Application::sjb_producer(&mut &native_save()[..]).unwrap();
    assert!(producer.starts_with("symjit 2."), "{producer}");
}

#[test]
fn a_native_save_with_a_sliced_function_is_refused() {
    let bytes = native_save();
    // with a binary `f` (the only kind this crate defines) and without one
    let e = err(sw::Application::load(&mut &bytes[..], &wasm_config(true)));
    assert!(
        e.contains("`f` as a sliced function") && e.contains("written by symjit 2."),
        "{e}"
    );
    let e = err(sw::Application::load(&mut &bytes[..], &wasm_config(false)));
    assert!(e.contains("`f` as a sliced function"), "{e}");
    // and as JSON
    let app = symjit::Application::load(&mut &bytes[..], &jit_config(Some(sliced()))).unwrap();
    let text = app.to_json().unwrap();
    let e = err(sw::Application::from_json(&text, &wasm_config(true)));
    assert!(e.contains("`f` as a sliced function"), "{e}");
}

#[test]
fn a_wasm_save_needs_a_binary_function() {
    let bytes = wasm_save();
    let back = sw::Application::load(&mut &bytes[..], &wasm_config(true)).unwrap();
    assert!(back.wasm().is_some());
    let e = err(sw::Application::load(&mut &bytes[..], &wasm_config(false)));
    assert!(
        e.contains("`f` (binary)") && e.contains("does not define"),
        "{e}"
    );

    // symjit: refused with a sliced `f`, loaded with a binary one
    let e = err(symjit::Application::load(
        &mut &bytes[..],
        &jit_config(Some(sliced())),
    ));
    assert!(
        e.contains("`f` as a binary function") && e.contains("written by symjit-wasm"),
        "{e}"
    );
    extern "C" fn f(x: f64, y: f64) -> f64 {
        10.0 * x + y
    }
    let mut d = symjit::Defuns::new();
    d.add_binary("f", f);
    let app = symjit::Application::load(&mut &bytes[..], &jit_config(Some(d))).unwrap();
    let mut outs = [f64::NAN];
    app.evaluate(&[0.5, 2.0], &mut outs);
    assert!(
        (outs[0] - (7.0 + 0.5204998778130465)).abs() < 1e-15,
        "{}",
        outs[0]
    );
}

#[test]
fn extended_options_round_trip() {
    let mut config = wasm_config(false);
    config.opt_ext = 0x8000_0000_0000_0001;
    let mut t = sw::Translator::new(config);
    t.set_num_params(1);
    t.append_fun(&sw::Slot::Out(0), "sin", &[sw::Slot::Param(0)], false)
        .unwrap();
    let app = t.compile().unwrap();
    let mut bytes = Vec::new();
    app.save(&mut bytes).unwrap();
    let back = sw::Application::load(&mut &bytes[..], &wasm_config(false)).unwrap();
    assert_eq!(back.config.opt_ext, 0x8000_0000_0000_0001);
    let jit = symjit::Application::load(&mut &bytes[..], &jit_config(None)).unwrap();
    assert_eq!(jit.config.opt_ext, 0x8000_0000_0000_0001);
}

/// a(x, y) = x y, sealed
fn wasm_applet() -> sw::Applet {
    let mut t = sw::Translator::new(wasm_config(false));
    t.set_num_params(2);
    t.append_mul(
        &sw::Slot::Out(0),
        &[sw::Slot::Param(0), sw::Slot::Param(1)],
        0,
    )
    .unwrap();
    t.compile().unwrap().seal().unwrap()
}

fn applet_config(define: &str) -> sw::Config {
    let mut config = wasm_config(false);
    let mut d = sw::Defuns::new();
    match define {
        "applet" => d.add_applet("a", wasm_applet()),
        "binary" => d.add_binary("a").unwrap(),
        _ => {}
    }
    config.set_defuns(d);
    config
}

#[test]
fn a_save_calling_an_applet_needs_the_applet() {
    // out0 = a(p0, p1) + p0, saved by this crate and by symjit
    let mut t = sw::Translator::new(applet_config("applet"));
    t.set_num_params(2);
    t.append_fun(
        &sw::Slot::Temp(0),
        "a",
        &[sw::Slot::Param(0), sw::Slot::Param(1)],
        false,
    )
    .unwrap();
    t.append_add(
        &sw::Slot::Out(0),
        &[sw::Slot::Temp(0), sw::Slot::Param(0)],
        0,
    )
    .unwrap();
    let mut ours = Vec::new();
    t.compile().unwrap().save(&mut ours).unwrap();

    let mut jit_applet = symjit::Translator::new(jit_config(None));
    jit_applet.set_num_params(2);
    jit_applet
        .append_mul(
            &symjit::Slot::Out(0),
            &[symjit::Slot::Param(0), symjit::Slot::Param(1)],
            0,
        )
        .unwrap();
    let mut d = symjit::Defuns::new();
    d.add_applet("a", jit_applet.compile().unwrap().seal().unwrap());
    let mut t = symjit::Translator::new(jit_config(Some(d)));
    t.set_num_params(2);
    t.append_fun(
        &symjit::Slot::Temp(0),
        "a",
        &[symjit::Slot::Param(0), symjit::Slot::Param(1)],
        false,
    )
    .unwrap();
    t.append_add(
        &symjit::Slot::Out(0),
        &[symjit::Slot::Temp(0), symjit::Slot::Param(0)],
        0,
    )
    .unwrap();
    let mut native = Vec::new();
    symjit::Storage::save(&t.compile().unwrap(), &mut native).unwrap();

    for bytes in [&ours, &native] {
        let mut back = sw::Application::load(&mut &bytes[..], &applet_config("applet")).unwrap();
        assert!(back.wasm().is_some());
        let mut outs = [f64::NAN];
        back.interpret(&[2.0, 5.0], &mut outs);
        assert_eq!(outs, [12.0]);

        let e = err(sw::Application::load(
            &mut &bytes[..],
            &applet_config("binary"),
        ));
        assert!(e.contains("`a` as an applet"), "{e}");
        let e = err(sw::Application::load(&mut &bytes[..], &applet_config("")));
        assert!(e.contains("`a` as an applet"), "{e}");
    }
}
