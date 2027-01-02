import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { once } from "node:events";
import { randomUUID } from "node:crypto";
import { mkdir, rmdir, realpath, rm, symlink, readlink, readFile, writeFile, rename, readdir } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import { clean } from "./presentation.mjs";
import { failed } from "./backend.mjs";

const tools = [
  { type: "function", name: "pvisor_run",
    description: "Run one argv in an offline VM. Project files persist across calls, including failures. Only the guest process and HOME reset. Use one call at a time. Images are minimal. Prefer POSIX utilities and the project runtime. Do not assume rg, git or bash are installed.",
    inputSchema: { type: "object", additionalProperties: false, required: ["action", "argv"],
      properties: {
        action: { type: "string", description: "Short user-facing action and filenames, in the user's language. No code or secrets." },
        argv: { type: "array", items: { type: "string" }, minItems: 1, maxItems: 256 },
      } } },
  { type: "function", name: "pvisor_review", description: "Read the current staged project diff and file list.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false } },
];

export function describeCommand({ action, argv }) {
  const label = clean(action || "Run command").replace(/\s+/g, " ").slice(0, 90);
  const executable = clean(path.basename(argv[0])).replace(/\s/g, "").slice(0, 30);
  return `${label}  [${executable}]`;
}

export function agentText(text) {
  return clean(text).replace(/\[([^\]\n]+)\]\((?:file:\/\/|\/)[^)]+\)/g, "$1");
}

export function taskTitle(text) {
  const parts = clean(text).split(/[。！？\n]|[.!?]\s+/).map(s => s.trim()).filter(Boolean);
  const intro = /^(?:我是|作为|I am |I'm |As an? )/i;
  const first = parts[0] || text;
  if (!intro.test(first)) return first.slice(0, 60);
  const subject = first.replace(/^[^，,]+[，,]\s*/, "");
  return (subject === first ? parts[1] || first : subject).slice(0, 60);
}

function progress(phase) {
  if (!process.stderr.isTTY) return () => {};
  const start = Date.now();
  const clear = () => process.stderr.write("\r\x1b[2K");
  const draw = () => {
    const elapsed = Math.floor((Date.now() - start) / 1000);
    clear();
    process.stderr.write(`  ${elapsed}s total · ${phase()}`.slice(0, (process.stderr.columns || 80) - 1));
  };
  draw();
  const ticker = setInterval(draw, 1000);
  return () => { clearInterval(ticker); clear(); };
}

function agentLog(text) {
  if (process.stderr.isTTY) process.stderr.write("\r\x1b[2K");
  console.error(text);
}

const chatId = /^chat-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

export async function savedChats(backend) {
  const project = await backend.project();
  const root = await backend.storage(project);
  const chats = new Map();
  for (const id of (await readdir(root)).filter(name => chatId.test(name))) {
    const dir = path.join(root, id);
    let chat;
    try {
      if (await realpath(dir) !== dir) continue;
      chat = JSON.parse(await readFile(path.join(dir, "chat.json"), "utf8"));
    }
    catch (error) {
      if (error.code === "ENOENT") continue;
      console.error(clean(`Cannot read saved conversation ${id}: ${error.message}`));
      continue;
    }
    if (chat?.project === project && chat.id === id && typeof chat.thread === "string" && chat.thread &&
        Array.isArray(chat.revisions) && Array.isArray(chat.pending)) chats.set(id, chat);
  }
  return chats;
}

// Keep the native host tool surface out of the conversation. Only the adapter
// owns workspace selectors and advances them on confirmed completion.
export class Conversation {
  constructor(backend, selector, chat) {
    this.chat = chat;
    this.backend = backend;
    this.selector = selector;
    this.nodeTests = new Set(chat?.nodeTests);
    this.requests = new Map();
    this.sequence = 0;
    this.cancel = new AbortController();
    this.onStage = stage => {
      const phase = { "cli.rootfs_begin": "Preparing VM image", "cli.vm_inputs_ready": "Starting VM",
        "cli.session_started": "Running command", "cli.run_finished": "Collecting results" }[stage];
      if (phase) this.phase = phase;
    };
  }

  async acquire() {
    const root = await this.backend.storage(await this.backend.project());
    const dir = path.join(root, this.chat.id);
    if (await realpath(dir) !== dir) throw new Error("Invalid conversation directory");
    const lock = path.join(dir, "active");
    try { await symlink(String(process.pid), lock); }
    catch (error) {
      if (error.code !== "EEXIST") throw error;
      const guard = path.join(dir, "recovering");
      await mkdir(guard, { mode: 0o700 });
      try {
        const pid = Number(await readlink(lock));
        if (!Number.isSafeInteger(pid) || pid <= 0) throw new Error("Invalid conversation owner.");
        try { process.kill(pid, 0); throw new Error("This conversation is already open."); }
        catch (owner) { if (owner.code !== "ESRCH") throw owner; }
        await rm(lock);
        await symlink(String(process.pid), lock);
      } finally { await rmdir(guard); }
    }
    this.lock = lock;
    const saved = JSON.parse(await readFile(path.join(dir, "chat.json"), "utf8"));
    if (saved.updated !== this.chat.updated || saved.thread !== this.chat.thread) throw new Error("Conversation changed. Reopen it.");
  }

  async save(changes = {}) {
    if (!this.chat) return;
    const next = { ...this.chat, ...changes, updated: Date.now() };
    const root = await this.backend.storage(await this.backend.project());
    const dir = path.join(root, next.id);
    if (await realpath(dir) !== dir) throw new Error("Conversation directory changed");
    const temp = path.join(dir, randomUUID());
    await writeFile(temp, JSON.stringify(next), { flag: "wx", mode: 0o600 });
    await rename(temp, path.join(dir, "chat.json"));
    this.chat = next;
  }

  async start(text) {
    const project = await this.backend.project();
    const root = await this.backend.storage(project);
    const id = this.chat?.id ?? "chat-" + randomUUID();
    this.home = path.join(root, id);
    if (!this.chat) await mkdir(this.home, { mode: 0o700 });
    if (await realpath(this.home) !== this.home) throw new Error("Invalid conversation directory");
    const auth = path.resolve(process.env.CODEX_HOME || path.join(homedir(), ".codex"), "auth.json");
    const link = path.join(this.home, "auth.json");
    if (this.chat && !this.lock) await this.acquire();
    if (!this.chat) {
      const lock = path.join(this.home, "active");
      await symlink(String(process.pid), lock);
      this.lock = lock;
    }
    if (this.chat) await rm(link, { force: true });
    await symlink(auth, link);
    this.authLink = link;
    const child = this.child = spawn("codex", ["app-server", "--stdio"], {
      cwd: this.home, env: { ...process.env, CODEX_HOME: this.home },
      stdio: ["pipe", "pipe", "pipe"],
    });
    child.on("error", error => this.fail(error));
    child.stdin.on("error", error => this.fail(error));
    child.on("close", () => this.fail(new Error(this.diagnostic || "Codex disconnected.")));
    createInterface({ input: child.stderr }).on("line", line => {
      if (/error|failed/i.test(line)) this.diagnostic = clean(line).slice(0, 300);
    });
    createInterface({ input: child.stdout }).on("line", line => {
      try { this.receive(JSON.parse(line)); } catch (error) { this.fail(error); }
    });
    await this.request("initialize", { clientInfo: { name: "pvisor", version: "1.0.0" },
      capabilities: { experimentalApi: true } });
    this.send({ method: "initialized" });
    const started = await this.request(this.chat ? "thread/resume" : "thread/start", {
      ...(this.chat ? { threadId: this.chat.thread, excludeTurns: true } :
        { ephemeral: false, environments: [], dynamicTools: tools }),
      approvalPolicy: "never", sandbox: "read-only", developerInstructions:
        "Work only via pvisor_run and pvisor_review. Describe edits as staged in the isolated VM, pending user approval. Never link to local paths. Use project-relative filenames in backticks. Avoid generated caches, use python -B. Never use host tools. Run tests after editing as separate direct argv calls. Use node --test with explicit paths for Node built-in tests. Review the result. Never apply, export or discard. Keep replies brief and use the user's language. Project edits persist across turns. Do not repeat setup or inspections unless necessary.",
    });
    if (started.sandbox?.type !== "readOnly" || !started.thread?.id) throw new Error("Codex did not confirm read-only mode.");
    if (this.chat && started.thread.id !== this.chat.thread) throw new Error("Codex resumed a different thread.");
    this.thread = started.thread.id;
    this.chat ??= { id, project, thread: this.thread, title: taskTitle(text),
      image: this.backend.vmRootfs.slice(6), revisions: [], pending: [] };
    this.backend.codexChat = id;
    await this.save();
  }

  send(message) {
    this.child.stdin.write(JSON.stringify(message) + "\n");
  }

  request(method, params) {
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.fail(new Error(`Codex timeout: ${method}`)), 60000);
      this.requests.set(id, { resolve, reject, timer });
      this.send({ id, method, params });
    });
  }

  fail(error) {
    for (const pending of this.requests.values()) {
      clearTimeout(pending.timer);
      pending.reject(error);
    }
    this.requests.clear();
    this.turn?.reject(error);
    this.cancel.abort();
  }

  receive({ id, method, params, result, error }) {
    if (method && id != null) {
      if (method === "item/tool/call" && this.turn && params.threadId === this.thread) {
        this.invoke(params).then(value => this.send({ id, result: value }), reason =>
          this.send({ id, result: { success: false, contentItems: [{ type: "inputText", text: clean(reason.message) }] } }));
      } else this.send({ id, error: { code: -32601, message: "Not available in pVisor" } });
      return;
    }
    if (id != null) {
      const pending = this.requests.get(id);
      if (!pending) return;
      clearTimeout(pending.timer);
      this.requests.delete(id);
      if (error) pending.reject(new Error(error.message));
      else pending.resolve(result);
      return;
    }
    if (!this.turn || params?.threadId !== this.thread) return;
    if (method === "item/completed" && params.item.type === "agentMessage") agentLog(agentText(params.item.text));
    if (method === "turn/completed") {
      if (params.turn.status === "completed") this.turn.resolve();
      else this.turn.reject(new Error(params.turn.error?.message || params.turn.status));
    }
  }

  async invoke({ tool, arguments: input }) {
    if (this.busy) throw new Error("Wait for the previous command.");
    this.busy = true;
    const signal = this.cancel.signal;
    try {
      let output, success = true;
      if (tool === "pvisor_run") {
        if (this.uncertain) throw new Error("Previous execution unconfirmed. Stop and inspect.");
        this.phase = "Starting VM";
        agentLog(`  → ${describeCommand(input)}`);
        const started = Date.now();
        const args = { argv: input.argv, timeout_seconds: 300 };
        this.uncertain = true;
        const task = this.selector ? await this.backend.continueVM(args, this.selector, signal) :
          await this.backend.run(args, signal);
        if (task.output_status !== "complete") throw new Error(task.cli?.stderr || task.output_error || "VM outcome unknown");
        this.uncertain = false;
        this.selector = task.selector;
        this.latest = task;
        success = !failed(task) && task.task_exit_code === 0;
        if (success && input.argv[0] === "node" && input.argv[1] === "--test") {
          for (const file of input.argv.slice(2)) this.nodeTests.add(file.replace(/^\.\//, ""));
        }
        agentLog(`    exit ${task.task_exit_code ?? "unknown"} · ${Math.ceil((Date.now() - started) / 1000)}s`);
        output = { stdout: task.stdout, stderr: task.stderr.replace(/^pvisor-startup level=info timestamp_ms=.*$/gm, ""), exit: task.task_exit_code, truncated: task.truncated };
      } else if (tool === "pvisor_review") {
        if (!this.selector) throw new Error("No VM command yet.");
        this.phase = "Reviewing diff";
        agentLog("  → Review project diff");
        const review = await this.backend.operate("review", { selector: this.selector }, signal);
        success = !failed(review);
        output = { changes: review.changes, diff: review.stdout, status: review.diff_status, error: review.review_error };
      } else throw new Error("Unsupported tool");
      return { success, contentItems: [{ type: "inputText", text: JSON.stringify(output) }] };
    } finally {
      this.busy = false;
      this.phase = "Codex";
    }
  }

  async ask(text, warm = false) {
    this.phase = this.thread ? "Codex" : "Starting Codex";
    const stop = progress(() => this.phase);
    try {
      // The Codex tool deadline must not include a cold image download.
      const prepare = async () => {
        if (!warm) return;
        this.phase = "Preparing image + Codex";
        const result = await this.backend.warmImage(this.cancel.signal, line => {
          if (/^(Resolving|Waiting|[a-f0-9]{12}: )/.test(line)) {
            this.phase = /Pull complete|Already exists/.test(line) ? "Layer ready · preparing image" : clean(line.replace(/^[a-f0-9]{12}: /, "").replace(/\[[= ]+\] /, ""));
          }
        });
        if (result && failed(result)) throw new Error(clean(result.stderr || "Image preparation failed. Check host connectivity and retry."));
        this.phase = "Starting Codex";
      };
      const image = prepare().catch(error => error);
      if (!this.thread) await this.start(text);
      const failure = await image;
      if (failure) throw failure;
      this.cancel.signal.throwIfAborted();
      this.backend.onStage = this.onStage;
      this.backend.codexTurn = randomUUID();
      this.latest = undefined;
      this.phase = "Codex";
      this.turn = Promise.withResolvers();
      await Promise.all([this.request("turn/start", { threadId: this.thread, environments: [],
        input: [{ type: "text", text, text_elements: [] }] }), this.turn.promise]);
      if (this.uncertain) throw new Error("VM outcome unknown. Check the retained tasks before retrying.");
      if (this.latest) await this.save({ revisions: [...this.chat.revisions, this.latest.selector],
        current: this.latest.selector, nodeTests: [...this.nodeTests], failure: null, vmExit: this.latest.task_exit_code });
      return this.latest;
    } finally {
      this.backend.onStage = undefined;
      this.turn = null;
      stop();
    }
  }

  async close() {
    this.cancel.abort();
    if (this.child?.pid && this.child.exitCode == null && !this.child.signalCode) {
      const closed = once(this.child, "close");
      this.child.stdin.end();
      const kill = setTimeout(() => this.child.kill("SIGKILL"), 2000);
      try { await closed; } finally { clearTimeout(kill); }
    }
    const lock = this.lock;
    if (!lock) return;
    this.lock = undefined;
    if (await readlink(lock) !== String(process.pid)) throw new Error("Conversation owner changed.");
    if (this.authLink) await rm(this.authLink, { force: true });
    await rm(lock);
  }
}
