import { emitKeypressEvents } from "node:readline";
import { fileReview } from "./file-review.mjs";
import { clean } from "./presentation.mjs";
import { applyWithApproval, failed } from "./backend.mjs";

const label = file => `${file.kind.padEnd(8)} ${JSON.stringify(file.path)}`;
const printable = line => clean(line).replace(/\t/g, "    ").replace(/[\x80-\x9f]/g, "�");

export function reviewPage(files, state, width, height) {
  const { cursor, selected, preview, offset, canRevise } = state;
  const limit = Math.min(files.length, Math.max(2, Math.floor(height / 3)));
  const first = Math.max(0, Math.min(cursor - Math.floor(limit / 2), files.length - limit));
  const rows = files.slice(first, first + limit).map((file, i) => {
    const stats = file.additions == null ? "" : `  +${file.additions} -${file.deletions}`;
    return `${first + i === cursor ? "›" : " "} [${selected.has(file.path) ? "x" : " "}] ${label(file)}${stats}`;
  });
  const header = `pVisor  /  ${state.project}  ·  ${selected.size}/${files.length} selected`;
  const focus = files[cursor];
  const body = preview || focus.diff || `Text diff unavailable (${focus.diff_status}).`;
  const title = preview ? state.mode : `Diff · ${cursor + 1}/${files.length} · ${JSON.stringify(focus.path)}`;
  const controls = preview ? `${state.confirm ? "[y] Confirm   " : ""}[b] Back   PgUp/PgDn Scroll   [q] Later` :
    `↑↓ Move  Space Pick  [a] All  Enter Preview  ${canRevise ? "[c] Chat  " : ""}[x] Discard  [q] Later`;
  const columns = Math.max(18, width - 3);
  const lines = printable(body).trimEnd().split("\n").flatMap(line => {
    const parts = [];
    let current = "", size = 0;
    for (const char of line) {
      const n = char.codePointAt(0) >= 0x1100 ? 2 : 1;
      if (size + n > columns) { parts.push(current); current = ""; size = 0; }
      current += char; size += n;
    }
    parts.push(current);
    return parts;
  });
  const page = Math.max(1, height - rows.length - 7);
  const top = Math.min(offset, Math.max(0, lines.length - page));
  const scroll = lines.length > page ? `  ·  ${top + 1}–${Math.min(top + page, lines.length)}/${lines.length} PgUp/PgDn` : "";
  const visible = lines.slice(top, top + page).map(line => "  " + line);
  const clip = line => {
    let out = "", size = 0;
    for (const char of printable(line)) {
      size += char.codePointAt(0) >= 0x1100 ? 2 : 1;
      if (size > width - 2) return out + "…";
      out += char;
    }
    return out;
  };
  return { page, top, text: [clip(header), ...rows.map(clip), "", clip(title + scroll),
    ...visible, "", clip(state.notice || ""), controls].join("\r\n") };
}

export async function inspect(backend, review, canRevise) {
  const files = fileReview(review);
  const { selector, project } = review;
  const token = review.review_context.review_id;
  const selected = new Set();
  const state = { project, selected, cursor: 0, offset: 0, canRevise };
  const input = process.stdin, out = process.stdout;
  const raw = input.isRaw;
  emitKeypressEvents(input);
  let accept, page;
  const key = (_, event) => {
    if (!accept || !event) return;
    const take = accept;
    accept = null;
    take(event.ctrl && event.name === "c" ? "q" : event.name);
  };
  const draw = () => {
    const view = reviewPage(files, state, out.columns || 90, out.rows || 26);
    page = view.page;
    state.offset = view.top;
    out.write("\x1b[H\x1b[2J" + view.text);
  };
  const read = async () => {
    draw();
    return new Promise(resolve => { accept = resolve; });
  };
  const confirm = async (mode, preview, enabled = true) => {
    Object.assign(state, { mode, preview, confirm: enabled, offset: 0, notice: "" });
    for (;;) {
      const command = await read();
      if (command === "y" && enabled) return true;
      if (command === "q") return "later";
      if (command === "b" || command === "escape") return false;
      scroll(command);
    }
  };
  const scroll = command => {
    if (command === "pageup") state.offset = Math.max(0, state.offset - page);
    if (command === "pagedown") state.offset += page;
  };
  const reset = () => Object.assign(state, { preview: "", offset: 0, notice: "" });
  input.on("keypress", key);
  out.on("resize", draw);
  input.setRawMode(true);
  input.resume();
  out.write("\x1b[?1049h\x1b[?25l");
  try {
    for (;;) {
      const command = await read();
      state.notice = "";
      if (command === "q" || command === "escape") return "later";
      if (command === "c" && canRevise) return "chat";
      if (command === "up" || command === "down") {
        state.cursor = (state.cursor + (command === "up" ? -1 : 1) + files.length) % files.length;
        state.offset = 0;
      }
      scroll(command);
      if (command === "space") {
        const name = files[state.cursor].path;
        if (!selected.delete(name)) selected.add(name);
      }
      if (command === "a") {
        if (selected.size === files.length) selected.clear();
        else for (const file of files) selected.add(file.path);
      }
      if (command === "x") {
        const decision = await confirm("Discard ALL remaining proposals? Written files stay.", files.map(label).join("\n"));
        if (decision) return decision === true ? "discard" : "later";
        reset();
      }
      if (command !== "return" && command !== "enter") continue;
      if (!selected.size) { state.notice = "Select files with Space first."; continue; }
      state.notice = "Checking selection…";
      draw();
      let later = false;
      const result = await applyWithApproval(backend, { selector, paths: [...selected] }, async preview => {
        const plan = JSON.parse(preview.stdout);
        if (plan.plan !== token || !plan.approval_id) throw new Error("Proposal changed. Review again.");
        const detail = [`Target ${JSON.stringify(project)}`, ...plan.selected.map(label),
          ...plan.required.map(file => "Required  " + label(file)), "", preview.diff || "No text diff available."];
        const choice = await confirm(`Write ${plan.selected.length} selected + ${plan.required.length} required?`, detail.join("\n"));
        later = choice === "later";
        if (choice === true) { state.notice = "Writing confirmed selection…"; draw(); }
        return choice === true;
      });
      if (later) return "later";
      if (!result) { reset(); continue; }
      if (failed(result)) throw new Error(result.stderr || result.summary || "Writeback failed. Check history.");
      const receipt = JSON.parse(result.stdout);
      if (receipt.status !== "applied" || !receipt.execution?.ledger_confirmed ||
          receipt.execution.recovery_required || receipt.execution.error) throw new Error("Writeback unconfirmed. Check history before retrying.");
      return "applied";
    }
  } finally {
    input.off("keypress", key);
    out.off("resize", draw);
    input.setRawMode(raw);
    input.pause();
    out.write("\x1b[?25h\x1b[?1049l");
  }
}
