import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import test from "node:test";
import { rates, sample } from "../scripts/io-writers.ts";

test("mapping and rates", () => {
  fs.mkdirSync("tmp", { recursive: true });
  const root = fs.mkdtempSync(path.join("tmp", "io-writers-test."));
  try {
    const cid = "a".repeat(64);
    const writeProc = (pid, size, start, command, cgroup) => {
      const p = path.join(root, String(pid));
      fs.mkdirSync(p, { recursive: true });
      fs.writeFileSync(path.join(p, "io"), `write_bytes: ${size}\n`);
      fs.writeFileSync(path.join(p, "stat"), `${pid} (name) S ${"0 ".repeat(18)}${start} 0\n`);
      fs.writeFileSync(path.join(p, "comm"), `${command}\n`);
      fs.writeFileSync(path.join(p, "cgroup"), `${cgroup}\n`);
    };
    writeProc(1, 100, 10, "nextest", `0::/user.slice/libpod-${cid}.scope`);
    writeProc(2, 200, 20, "nextest", `0::/docker/${cid}`);
    writeProc(3, 1, 30, "old", "0::/system.slice");
    let first = sample(root);
    writeProc(1, 20000100, 10, "nextest", `0::/user.slice/libpod-${cid}.scope`);
    writeProc(2, 40000200, 20, "nextest", `0::/docker/${cid}`);
    writeProc(3, 90000000, 31, "new", "0::/system.slice");
    const rows = rates(first, sample(root), { [cid]: "job-123" }, 20);
    assert.deepEqual(rows, [
      ["job-123", "nextest", "2", 2.0],
      ["job-123", "nextest", "1", 1.0],
    ]);
    writeProc(4, 100, 40, "host", "0::/system.slice");
    first = sample(root);
    writeProc(4, 10000100, 40, "host", "0::/system.slice");
    writeProc(1, 100, 10, "nextest", `0::/user.slice/libpod-${cid}.scope`);
    assert.deepEqual(rates(first, sample(root), {}, 20), [["(host)", "host", "4", 0.5]]);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("waited child is inclusive and not summed", { skip: !fs.existsSync("/proc/self/io") }, async () => {
  fs.mkdirSync("tmp", { recursive: true });
  const dir = fs.mkdtempSync(path.join("tmp", "io-writers-proc."));
  const code = `
    import fs from "node:fs";
    import readline from "node:readline";
    const rl = readline.createInterface({ input: process.stdin });
    const nextLine = () => new Promise((r) => rl.once("line", r));
    process.stdout.write("ready\\n");
    await nextLine();
    const fd = fs.openSync(process.argv[1], "w");
    fs.writeSync(fd, Buffer.alloc(2_000_000, 0x78));
    fs.fsyncSync(fd);
    fs.closeSync(fd);
    process.stdout.write("written\\n");
    await nextLine();
    rl.close();
  `;
  const beforeParent = sample("/proc");
  const child = spawn(process.execPath, ["--input-type=module", "-e", code, path.join(dir, "data")], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  const rl = readline.createInterface({ input: child.stdout });
  const nextLine = () => new Promise((r) => rl.once("line", r));
  try {
    assert.equal((await nextLine()).trim(), "ready");
    const beforeChild = sample("/proc");
    child.stdin.write("\n");
    assert.equal((await nextLine()).trim(), "written");
    const afterChild = sample("/proc");
    child.stdin.write("\n");
    const exitCode = await new Promise((r) => child.once("exit", r));
    assert.equal(exitCode, 0);
    const afterParent = sample("/proc");

    const pid = String(child.pid);
    const parent = String(process.pid);
    const childRate = rates(beforeChild, afterChild, {}, 1);
    const parentRate = rates(beforeParent, afterParent, {}, 1);
    assert.ok(childRate.find((r) => r[2] === pid)[3] >= 2);
    assert.ok(parentRate.find((r) => r[2] === parent)[3] >= 2);
    const merged = new Map(afterChild);
    merged.set(parent, afterParent.get(parent));
    const combined = rates(beforeChild, merged, {}, 1);
    assert.equal(combined.filter((r) => r[2] === pid || r[2] === parent).length, 2);
  } finally {
    rl.close();
    child.kill();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
