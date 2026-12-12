// For tests/wasm.rs (`sliced_functions_run_in_webassembly`): the compiler of tests/sliced
// (argv[2]) translates Symbolica instructions calling Rust closures (`sliced_defuns`); their
// modules run in the compiler's memory, linked by symjit.mjs.
//
// Reads {"text", "cases": [{"name", "complex", "opt", "points"}]} from stdin and prints
// {"results": [{"name", "obs"}], "errors": [...]} (numbers as in tests/runner.mjs).

import { readFileSync } from "node:fs";
import { SymjitCompiler } from "../js/compiler.mjs";
import { SymjitModel, isShared } from "../js/symjit.mjs";

const encode = (v) => (Number.isFinite(v) && !Object.is(v, -0) ? v : Object.is(v, -0) ? "-0" : String(v));
const decode = (v) => (typeof v === "string" ? (v === "-0" ? -0 : Number(v)) : v);

const compiler = await SymjitCompiler.load(readFileSync(process.argv[2]));
const req = JSON.parse(readFileSync(0, "utf8"));
const results = [], errors = [];
for (const c of req.cases) {
    const df = compiler.exports.sliced_defuns(c.complex ? 1 : 0);
    try {
        const bytes = compiler.translate(req.text, 3, c.opt, df);
        const module = await WebAssembly.compile(bytes);
        if (!isShared(module)) throw new Error(`${c.name}: not a shared module`);
        // without the linker: refused
        try {
            await SymjitModel.compile(bytes);
            errors.push(`${c.name}: instantiated without the linker`);
        } catch (e) { /* expected */ }
        const model = await SymjitModel.compile(bytes, {}, compiler.linker);
        const obs = [];
        for (const p of c.points) {
            const x = p.map(decode);
            obs.push(Array.from(model.evaluate(x)).map(encode));
            // the compiler stays usable between calls (its memory is shared)
            compiler.translate(req.text, 3, c.opt, df);
        }
        model.free();
        results.push({ name: c.name, obs });
    } finally {
        compiler.exports.finalize_defuns(df);
    }
}
console.log(JSON.stringify({ results, errors }));
