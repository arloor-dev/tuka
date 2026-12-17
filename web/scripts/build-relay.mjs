import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";

const cwd = "../daemon";
const root = execFileSync("go", ["env", "GOROOT"], { cwd, encoding: "utf8" }).trim();
execFileSync("go", ["build", "-trimpath", "-ldflags=-s -w", "-o", "../web/public/tuka-relay.wasm", "./cmd/relaywasm"], {
  cwd, env: { ...process.env, GOOS: "js", GOARCH: "wasm", CGO_ENABLED: "0" }, stdio: "inherit",
});
rmSync("public/tuka-wasm-exec.js", { force: true });
writeFileSync("public/tuka-wasm-exec.js", readFileSync(join(root, "lib", "wasm", "wasm_exec.js")));
