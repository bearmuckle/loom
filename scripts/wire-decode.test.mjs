import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const root = fileURLToPath(new URL("..", import.meta.url));

test("the wasm build decodes the binary wire fixtures from an ArrayBuffer", async () => {
  execFileSync(
    "cargo",
    ["build", "--locked", "--release", "-p", "loom-protocol", "--example", "browser_decode",
      "--target", "wasm32-unknown-unknown"],
    { cwd: root, stdio: "inherit" },
  );
  const target = process.env.CARGO_TARGET_DIR ?? join(root, "target");
  const file = await readFile(
    join(target, "wasm32-unknown-unknown/release/examples/browser_decode.wasm"),
  );
  const buffer = file.buffer.slice(file.byteOffset, file.byteOffset + file.byteLength);
  const module = await WebAssembly.compile(buffer);
  // Decoding calls no host function; the imports other code in the dependency
  // tree declares only have to exist.
  const imports = {};
  for (const { module: name, name: field, kind } of WebAssembly.Module.imports(module)) {
    assert.equal(kind, "function", `unexpected ${kind} import ${name}.${field}`);
    (imports[name] ??= {})[field] = () => {
      throw new Error(`decoding called the host function ${name}.${field}`);
    };
  }
  const { exports } = await WebAssembly.instantiate(module, imports);
  const lines = async (name) =>
    (await readFile(join(root, "crates/loom-protocol/tests/fixtures/wire", name), "utf8"))
      .trim()
      .split("\n").length;
  assert.equal(
    exports.loom_decode_fixtures(),
    (await lines("frames.hex")) + (await lines("compressed.hex")),
  );
});
