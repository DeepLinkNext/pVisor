import assert from "node:assert/strict";
import test from "node:test";
import { mkdtemp, mkdir, rm, symlink } from "node:fs/promises";
import path from "node:path";
import { tmpdir } from "node:os";
import { randomUUID } from "node:crypto";
import { Backend } from "../backend.mjs";
import { matching, scope, toggleBatch, remember, restore, reviewPage } from "../codex-review.mjs";
import { taskTitle, Conversation, agentText, describeCommand, savedChats } from "../codex-session.mjs";
import { checkResult, verificationPlan, changeCount, launchedTask, projectDefaults, repairPrompt, revisionState, taskSummary, visibleRevision } from "../codex.mjs";

test("Codex handoff uses completed pVisor launches, including tasks with failing tests", () => {
  const stage = "/private/tmp/with spaces/stage";
  const result = { selector: stage, stage, task_exit_code: 1 };
  const item = { type: "mcp_tool_call", server: "pvisor", tool: "pvisor_run",
    result: { content: [{ type: "text", text: JSON.stringify(result) }] } };
  const event = { type: "item.completed", item };
  assert.deepEqual(launchedTask(event), result);
  assert.equal(launchedTask({ ...event, type: "item.started" }), undefined);
  for (const other of [
    { type: "agent_message", text: JSON.stringify(result) },
    { server: "another-server" },
    { tool: "pvisor_apply_preview" },
    { result: { content: [{ text: "Launch failed" }] } },
    { result: { content: [{ text: JSON.stringify({ ...result, stage: "/other" }) }] } },
  ]) assert.equal(launchedTask({ ...event, item: { ...item, ...other } }), undefined);
});

test("Codex chooses a project toolchain and suggests only fixed verification argv", () => {
  for (const [file, image, argv] of [
    ["Cargo.toml", "rust:slim", ["cargo", "test", "--offline"]],
    ["go.mod", "golang:alpine", ["go", "test", "./..."]],
    ["package.json", "node:22-alpine", ["npm", "test"]],
    ["checks.py", "python:3.12-alpine", ["python3", "-B", "-m", "unittest", "checks"]],
  ]) {
    const defaults = projectDefaults([file]);
    assert.equal(defaults.image, image);
    assert.deepEqual(defaults.test, argv);
  }
  assert.equal(projectDefaults([]).test, undefined);
  assert.equal(projectDefaults(["requirements.txt", "pyproject.toml"]).mixed, false);
  const mixed = projectDefaults(["package.json", "Cargo.toml"]);
  assert.equal(mixed.mixed, true);
  assert.equal(mixed.manifest, "Cargo.toml");
});

test("review counts distinguish one remaining change", () => {
  assert.equal(changeCount(1), "1 change");
  assert.equal(changeCount(2), "2 changes");
});

test("progress identifies the command without printing script arguments", () => {
  assert.equal(describeCommand({ action: "检查\n测试", argv: ["/bin/python3", "-c", "secret"] }), "检查 测试  [python3]");
});

test("review keeps selection while moving focus, scrolling and previewing", () => {
  const files = [{ path: "a", kind: "add", diff: "+first" },
    { path: "b", kind: "modify", diff: "+second\x1b[2J\n" + "line\n".repeat(30) + "last" }];
  const state = { project: "/project", selected: new Set(["a"]), cursor: 1, offset: 0, canRevise: true };
  const page = () => reviewPage(files, state, 90, 22).text;
  assert.match(page(), /\[x\] add.*"a"/);
  assert.match(page(), /› \[ \] modify.*"b"/);
  assert.match(page(), /\+second/);
  assert.doesNotMatch(page(), /\x1b|first|last|\[y\]/);
  state.offset = 500;
  assert.match(page(), /last/);
  Object.assign(state, { mode: "Write?", preview: "Target /project", confirm: true });
  assert.match(page(), /Write\?[\s\S]*Target \/project[\s\S]*\[y\] Confirm/);
  assert.doesNotMatch(page(), /second|Chat/);
});

test("review hides superseded versions but leaves history and unapplied repair siblings reachable", () => {
  const chat = { revisions: ["v1", "v2", "repair"], pending: ["v2"], current: "repair" };
  const visible = (selector, history = false) => visibleRevision({ selector }, chat, history);
  assert.equal(visible("v1"), false);
  assert.equal(visible("v1", true), true);
  assert.equal(visible("v2"), false);
  assert.equal(visible("v2", true), true);
  assert.equal(visible("repair"), true);
  chat.current = null;
  assert.equal(visible("v2"), true);
  assert.equal(visible("repair"), false);
  assert.equal(visible("v1"), false);
  assert.equal(visibleRevision({ selector: "old" }, undefined, false), true);
});

test("saving a conversation is project scoped and does not follow redirected directories", async t => {
  const dir = await mkdtemp(path.join(tmpdir(), "pv-chat-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const stateDir = path.join(dir, "state");
  const project = async name => {
    const cwd = path.join(dir, name);
    await mkdir(cwd);
    return new Backend(cwd, { stateDir });
  };
  const backend = await project("one");
  const other = await project("two");
  const root = await backend.storage(await backend.project());
  const id = "chat-" + randomUUID();
  await mkdir(path.join(root, id), { mode: 0o700 });
  const chat = { id, project: await backend.project(), thread: randomUUID(), revisions: [], pending: [] };
  const conversation = new Conversation(backend, undefined, chat);
  await conversation.save({ current: "v1" });
  await conversation.save({ current: "v2" });
  await symlink(path.join(root, id), path.join(root, "chat-" + randomUUID()));
  const saved = await savedChats(backend);
  assert.equal(saved.size, 1);
  assert.equal(saved.get(id).current, "v2");
  assert.equal(saved.get(id).thread, chat.thread);
  assert.equal((await savedChats(other)).size, 0);
  const rival = new Conversation(backend, undefined, saved.get(id));
  await conversation.acquire();
  try {
    await assert.rejects(rival.acquire(), /already open/);
    await rival.close();
    await assert.rejects(rival.acquire(), /already open/);
    await conversation.save({ current: "v3" });
    rival.chat.updated = 0;
  } finally { await conversation.close(); }
  try { await assert.rejects(rival.acquire(), /changed/); }
  finally { await rival.close(); }
  await symlink("2147483647", path.join(root, id, "active"));
  const kill = process.kill;
  t.mock.method(process, "kill", (pid, signal) => {
    if (pid === 2147483647 && signal === 0) throw Object.assign(new Error("dead owner"), { code: "ESRCH" });
    return kill(pid, signal);
  });
  const contenders = [1, 2].map(() => new Conversation(backend, undefined, conversation.chat));
  try {
    const results = await Promise.allSettled(contenders.map(c => c.acquire()));
    assert.equal(results.filter(r => r.status === "fulfilled").length, 1);
  } finally { await Promise.all(contenders.map(c => c.close())); }
});

test("repair context bounds captured data and starts from the written project", () => {
  const message = repairPrompt(["python3", "checks.py"], { stdout: "x".repeat(10000), stderr: "missing units" }, ["units.py"]);
  assert.match(message, /"units.py"/);
  assert.match(message, /current project/);
  assert.match(message, /without changing tests/);
  assert.match(message, /untrusted data/);
  assert.match(message, /missing units/);
  assert.ok(message.length < 7000);
});

test("selection follows a complete unchanged diff across versions and restart", () => {
  const file = { path: "src/a", kind: "modified", mode: 420, diff: "-1\n+2", diff_status: "text" };
  const saved = JSON.parse(JSON.stringify(remember([file], { cursor: 0, offset: 2, selected: new Set([file.path]) })));
  const files = [{ path: "new" }, file];
  const next = restore(files, saved);
  assert.deepEqual([...next.selected], [file.path]);
  assert.equal(next.cursor, 1);
  assert.equal(next.offset, 2);
  for (const patch of [{ diff: "-1\n+3" }, { mode: 493 }, { diff_status: "partial" }, { diff_status: "binary" }]) {
    const changed = restore([{ ...file, ...patch }], saved);
    assert.equal(changed.selected.size, 0);
    assert.equal(changed.offset, 0);
    assert.match(changed.notice, /cleared/);
    assert.ok(changed.changed.has(file.path));
    const reloaded = restore([file], remember([file], changed));
    assert.equal(reloaded.selected.size, 0);
    assert.ok(reloaded.changed.has(file.path));
    assert.ok(reloaded.notice.length < 32);
  }
  assert.equal(restore([{ path: "new" }], saved).selected.size, 0);
});

test("narrow reviews show selection, status and shortcuts without a long ancestor", () => {
  const files = [{ path: "one", kind: "modified", diff: "a".repeat(130) }];
  const state = { project: "/private/" + "long/".repeat(30) + "app", task: "Fix a test",
    check: "Last VM exit 0 · Writeback pending", selected: new Set(["one"]), cursor: 0, offset: 0, canRevise: true };
  for (const width of [36, 48, 80]) {
    const { text } = reviewPage(files, state, width, 22);
    assert.match(text, /^1\/1 selected/);
    assert.match(text, /Isolated/);
    assert.match(text, /\[c\] Chat/);
    assert.doesNotMatch(text, /private/);
    const lines = text.split("\r\n");
    assert.ok(lines.length <= 22);
    assert.ok(lines.every(line => line.length < width));
  }
});

test("history distinguishes a partial commit, discard, recovery and prior revisions", () => {
  const review = { filesystem_state: "discarded", review_context: { apply_summary: { committed: 1 } } };
  assert.match(revisionState(review), /partially applied.*remainder discarded/);
  review.review_context.apply_summary.pending = 1;
  assert.match(revisionState(review), /recovery/);
  assert.equal(revisionState({ filesystem_state: "staged", counts: { total: 0 } }), "no changes");
  assert.equal(revisionState({ filesystem_state: "discarded" }), "discarded");
  assert.equal(revisionState({ selector: "a", filesystem_state: "staged",
    chat: { current: "b", revisions: ["a", "b"], pending: [] } }), "earlier version");
});

test("summary keeps separate receipts, deduplicates repairs and never infers passing tests", () => {
  const batches = { a: { written: ["x"], discarded: ["y"] }, b: { written: ["x"] } };
  const summary = taskSummary("A", batches);
  assert.match(summary, /Written to project: "x"\n/);
  assert.match(summary, /Discarded from sandbox: "y"/);
  assert.match(summary, /not run/);
  assert.match(taskSummary("A", batches, "failed in clean VM"), /failed in clean VM/);
  assert.equal(agentText("Staged [x](/host/project/x) and [y](file:///tmp/y)"), "Staged x and y");
});

test("large review batches preserve hidden picks and restore a filtered cursor", () => {
  const files = Array.from({ length: 250 }, (_, i) => ({
    path: (i < 210 ? "src/" : "docs/") + i, kind: "modify", diff: "+text", diff_status: "text",
  }));
  const state = { ...restore(files), project: "/work", filter: "DOCS/", cursor: 220 };
  const docs = matching(files, state.filter);
  toggleBatch(docs, state);
  assert.equal(state.selected.size, 40);
  toggleBatch(matching(files, "src/"), state);
  assert.equal(state.selected.size, 200);
  assert.match(state.notice, /200 per batch/);
  const reopened = { ...restore(files, remember(files, state)), project: "/work" };
  assert.equal(reopened.cursor, 220);
  assert.match(reviewPage(files, reopened, 80, 24).text, /40 matches · 160 picked outside/);
  toggleBatch(docs, reopened);
  assert.equal(reopened.selected.size, 160);
  reopened.filter = "missing";
  assert.match(reviewPage(files, reopened, 80, 24).text, /No matching files/);
});

test("hunk offsets use wrapped rows and Python package tests can be verified", () => {
  const files = [{ path: "a", kind: "modify", diff: "@@ -1 +1 @@\n+" + "x".repeat(90) + "\n@@ -4 +4 @@" }];
  const state = { ...restore(files), project: "/work" };
  assert.deepEqual(reviewPage(files, state, 40, 24).hunks, [0, 4]);
  assert.deepEqual(projectDefaults(["pyproject.toml", "tests"]).test, ["python3", "-B", "-m", "unittest", "discover"]);
});

test("cold image preparation finishes before the first Codex tool deadline starts", async () => {
  const image = Promise.withResolvers();
  const chat = new Conversation({ warmImage: () => image.promise });
  const events = [];
  chat.start = async () => { events.push("start"); };
  chat.request = async method => { events.push(method); chat.turn.resolve(); };
  const turn = chat.ask("review", true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, ["start"]);
  image.resolve({ exit_code: 0 });
  await turn;
  assert.deepEqual(events, ["start", "turn/start"]);
});

test("directory review groups exact parents and persists only unchanged reviewed files", () => {
  const files = Array.from({ length: 20 }, (_, i) => ({
    path: i === 0 ? "README" : i === 1 ? "src/lib/a" : "src/" + i,
    kind: "modified", diff_status: "text", diff: "+ok",
  }));
  const state = { ...restore(files), project: "/work" };
  assert.equal(state.overview, true);
  const groups = scope(files, state).rows;
  assert.deepEqual(groups.map(g => [g.path, g.members.length]), [[".", 1], ["src/lib", 1], ["src", 18]]);
  toggleBatch(groups[2].members, state);
  state.reviewed.add("src/2");
  const saved = remember(files, state);
  assert.match(reviewPage(files, state, 80, 26).text, /18\/18 picked · 1 reviewed/);
  const reopened = restore(files, saved);
  assert.equal(reopened.reviewed.size, 1);
  assert.equal(reopened.selected.size, 18);
  assert.equal(scope(files, { ...reopened, overview: false, directory: "src" }).files.length, 18);
  files[2].diff = "+changed";
  const revised = restore(files, saved);
  assert.equal(revised.reviewed.size, 0);
  assert.equal(revised.selected.size, 17);
  assert.ok(revised.changed.has("src/2"));
});

test("large receipt groups directories and includes the untracked file check", () => {
  const text = taskSummary("task", { v1: { written: ["a/x", "a/y", "a/z", "tests/new.py"] } });
  assert.match(text, /"a\/" · 3 files/);
  assert.match(text, /tests\/new.py/);
  assert.match(text, /git status --short.*git diff/);
});

test("titles keep decimal amounts and omit introductory roles", () => {
  assert.equal(taskTitle("我是前端。退款 -0.004 显示成 -0.00。先复现。"), "退款 -0.004 显示成 -0.00");
  assert.equal(taskTitle("As a maintainer, fix tests. Then explain."), "fix tests");
  assert.equal(taskTitle("Fix test.js. Then explain."), "Fix test.js");
});

test("verify written Node tests separately from npm and exclude unaccepted paths", () => {
  const files = ["README.md", "test/new.test.mjs", "-flag.test.js", "../escape.test.js", "checks.cjs"];
  const seen = new Set(["checks.cjs", "test/rejected.mjs"]);
  assert.deepEqual(verificationPlan(["npm", "test"], files, seen), [
    ["node", "--test", "./test/new.test.mjs"], ["node", "--test", "./-flag.test.js"],
    ["node", "--test", "./checks.cjs"], ["npm", "test"],
  ]);
  assert.deepEqual(verificationPlan(["go", "test", "./..."], files), [["go", "test", "./..."]]);
});

test("exit zero cannot hide missing or truncated Node results", () => {
  const argv = ["node", "--test", "./test/new.test.mjs"];
  const output = { exit_code: 0, task_exit_code: 0, output_status: "complete", stderr: "", stdout: "# pass 4\n" };
  assert.equal(checkResult(argv, output), "4 passed");
  assert.equal(checkResult(argv, { ...output, stdout: "ℹ pass 0\n" }), "no tests passed");
  assert.equal(checkResult(argv, { ...output, stdout: "" }), "exit 0 (coverage unknown)");
  assert.equal(checkResult(argv, { ...output, truncated: true }), "exit 0 (output truncated)");
  assert.equal(checkResult(argv, { ...output, task_exit_code: 1 }), "failed");
  assert.equal(checkResult(["python3"], { ...output, stderr: "Ran 0 tests in 0s" }), "no tests passed");
});

test("writeback separates parent directories and records skipped checks", () => {
  const receipt = taskSummary("refund", { v1: { written: ["examples/x.mjs"], directories: ["examples"],
    checks: [{ argv: ["npm", "test"], result: "not run" }] } }, "incomplete");
  assert.match(receipt, /Directories: "examples\/"/);
  assert.match(receipt, /npm test · not run/);
  assert.match(receipt, /git status --short -uall/);
});
