import path from "node:path";
import { createHash } from "node:crypto";
import { emitKeypressEvents } from "node:readline";
import { fileReview } from "./file-review.mjs";
import { clean } from "./presentation.mjs";
import { applyWithApproval, failed } from "./backend.mjs";

const label = file => `${file.kind.padEnd(8)} ${JSON.stringify(file.path)}`;
const printable = line => clean(line).replace(/\t/g, "    ").replace(/[\x80-\x9f]/g, "�");

function fingerprint(file) {
  if (file.diff_status !== "text" || !file.diff) return null;
  return createHash("sha256").update(JSON.stringify(file)).digest("hex");
}

export function remember(files, state) {
  return { overview: state.overview, directory: state.directory,
    reviewed: files.filter(file => state.reviewed?.has(file.path)).map(file => [file.path, fingerprint(file)]),
    filter: state.filter, focus: files[state.cursor].path, offset: state.offset,
    picks: files.filter(file => state.selected.has(file.path) || state.changed?.has(file.path))
      .map(file => [file.path, state.selected.has(file.path) ? fingerprint(file) : null]) };
}

export function restore(files, saved) {
  const picks = new Map(saved?.picks);
  const selected = new Set();
  const seen = new Map(saved?.reviewed);
  const reviewed = new Set();
  const changed = new Set();
  for (const file of files) {
    if (seen.get(file.path) && seen.get(file.path) === fingerprint(file)) reviewed.add(file.path);
    if (!picks.has(file.path)) continue;
    if (picks.get(file.path) && picks.get(file.path) === fingerprint(file)) selected.add(file.path);
    else changed.add(file.path);
  }
  const cursor = files.findIndex(file => file.path === saved?.focus);
  const lost = picks.size - selected.size;
  const directory = files.some(f => parent(f) === saved?.directory) ? saved.directory : undefined;
  const overview = saved?.overview ?? (files.length > 12 && new Set(files.map(parent)).size > 1);
  return { selected, changed, reviewed, directory, overview, filter: saved?.filter || "", cursor: Math.max(0, cursor),
    offset: cursor >= 0 && !changed.has(saved.focus) ? saved.offset : 0,
    notice: lost ? `${lost} cleared · ${changed.size ? "recheck ! files" : "files removed"}` : "" };
}

const cells = c => c.codePointAt(0) >= 0x1100 ? 2 : 1;

function wrap(text, columns) {
  const parts = [];
  let line = "", size = 0;
  for (const word of text.match(/\s+|\S+/gu) ?? []) {
    const length = [...word].reduce((n, c) => n + cells(c), 0);
    if (line && length <= columns && size + length > columns) {
      parts.push(line); line = ""; size = 0;
    }
    for (const char of word) {
      if (size + cells(char) > columns) { parts.push(line); line = ""; size = 0; }
      line += char;
      size += cells(char);
    }
  }
  parts.push(line);
  return parts;
}

export function matching(files, filter) {
  const term = filter?.toLowerCase();
  return term ? files.filter(file => file.path.toLowerCase().includes(term)) : files;
}

export function toggleBatch(files, state) {
  const { selected } = state;
  const remove = files.every(file => selected.has(file.path)) ||
    (files.length > 200 && selected.size === 200 && files.some(file => selected.has(file.path)));
  for (const { path } of files) {
    if (remove) selected.delete(path);
    else if (selected.size < 200) {
      selected.add(path);
      state.changed.delete(path);
    } else if (!selected.has(path)) {
      state.notice = "200 per batch. Preview now or narrow the filter.";
      break;
    }
  }
}

const parent = file => path.posix.dirname(file.path);

export function scope(all, state) {
  const matches = matching(all, state.filter);
  const files = state.directory ? matches.filter(file => parent(file) === state.directory) : matches;
  if (!state.overview || state.preview) return { files, rows: files };
  const rows = Array.from(Map.groupBy(files, parent), ([dir, members]) => ({
    path: dir, members, picked: members.filter(f => state.selected.has(f.path)).length,
    reviewed: members.filter(f => state.reviewed.has(f.path)).length,
  }));
  return { files, rows };
}

export function reviewPage(all, state, width, height) {
  const { selected, preview, offset, canRevise, filter, editing } = state;
  const { files: members, rows: files } = scope(all, state);
  const overview = state.overview && !preview;
  const cursor = Math.max(0, overview ? files.findIndex(row => row.path === parent(all[state.cursor])) : files.indexOf(all[state.cursor]));
  const columns = Math.max(4, width - 1);
  const clip = line => {
    let out = "", size = 0;
    for (const char of printable(line).replace(/\n/g, " ")) {
      size += cells(char);
      if (size > columns - 1) return out + "…";
      out += char;
    }
    return out;
  };
  const controls = editing ? ["Enter Finish", "Esc Clear"] : preview ? [...(state.confirm ? ["[y] Confirm"] : []), "[b] Back", "[n/p] Hunk", "PgUp/PgDn Scroll", "[q] Later"] :
    ["↑↓ Move", overview ? "→ Open" : "← Dirs", overview ? "Space Pick dir" : "Space Pick",
      members.length > 200 ? "[a] Batch" : state.directory ? "[a] Folder" : filter ? "[a] Matches" : "[a] All",
      "[/] Filter", ...(overview ? [] : ["[r] Reviewed", "[n/p] Hunk"]), "Enter Preview", ...(canRevise ? ["[c] Chat"] : []), filter || state.directory ? "Esc Clear" : "[x] Discard", "[q] Later"];
  const footer = [""];
  for (const control of controls) {
    const line = [footer.at(-1), control].filter(Boolean).join("  ");
    if (line.length > columns && footer.at(-1)) footer.push(control);
    else footer[footer.length - 1] = line;
  }
  const header = [clip(`${selected.size}/${all.length} selected · pVisor / ${path.basename(state.project)}`)];
  if (!preview && (editing || filter || state.directory)) {
    const hidden = selected.size - members.filter(file => selected.has(file.path)).length;
    header.push(clip(`${members.length} matches · ${hidden} picked outside · ${state.directory ?? "/" + filter}${editing ? "_" : ""}`));
  }
  if (state.task && height >= 18 && !overview) header.push(clip(state.task));
  const status = state.written ? `${state.written} written · remaining edits isolated` : "Isolated · no edits written yet";
  header.push(...wrap(status, columns));
  if (state.check) header.push(...wrap(state.check, columns));
  const available = height - header.length - footer.length - 4;
  const limit = preview ? 0 : Math.min(files.length, Math.max(1, Math.floor(available / 3)));
  const first = Math.max(0, Math.min(cursor - Math.floor(limit / 2), files.length - limit));
  const rows = files.slice(first, first + limit).map((file, i) => {
    if (overview) {
      const mark = !file.picked ? " " : file.picked === file.members.length ? "x" : "-";
      return clip(`${first+i === cursor ? "›" : " "} [${mark}] ${file.picked}/${file.members.length} picked · ${file.reviewed} reviewed · ${JSON.stringify(file.path + "/")}`);
    }
    const stats = file.additions == null ? "" : `  +${file.additions} -${file.deletions}`;
    const mark = state.changed?.has(file.path) ? "! " : state.reviewed?.has(file.path) ? "✓ " : "";
    return clip(`${first + i === cursor ? "›" : " "} [${selected.has(file.path) ? "x" : " "}] ${mark}${label(file)}${stats}`);
  });
  const focus = files[cursor];
  const body = preview || (overview && focus ? focus.members.map(f =>
    `[${selected.has(f.path) ? "x" : " "}] ${state.changed.has(f.path) ? "!" : state.reviewed.has(f.path) ? "✓" : " "} ${label(f)}`).join("\n") : focus ? focus.diff || `Text diff unavailable (${focus.diff_status}).` : "No matching files. Esc clears the filter.");
  const title = preview ? state.mode : (!focus ? "Filter" : overview ? `Directory ${cursor + 1}/${files.length} · ${focus.path}/` : `Diff ${cursor + 1}/${files.length} · ${JSON.stringify(focus.path)}`);
  const lines = [], hunks = [];
  for (const line of printable(body).trimEnd().split("\n")) {
    if (line.startsWith("@@ ")) hunks.push(lines.length);
    lines.push(...wrap(line, columns - 2));
  }
  const page = Math.max(1, available - rows.length);
  const top = Math.min(offset, Math.max(0, lines.length - page));
  const scroll = lines.length > page ? ` PgUp/PgDn ${top + 1}–${Math.min(top + page, lines.length)}/${lines.length}` : "";
  const visible = lines.slice(top, top + page).map(line => "  " + line);
  return { page, top, hunks, text: [...header, "", ...rows, "", clip(preview ? title + scroll : (scroll ? scroll.trim() + " · " : "") + title),
    ...visible, clip(state.notice || ""), ...footer].join("\r\n") };
}

export async function inspect(backend, review, canRevise, context = {}) {
  const files = fileReview(review);
  const { selector, project } = review;
  const token = review.review_context.review_id;
  const state = { project, canRevise, ...context, ...restore(files, context.saved) };
  const { selected } = state;
  const input = process.stdin, out = process.stdout;
  const raw = input.isRaw;
  emitKeypressEvents(input);
  let accept, page, hunks;
  const refocus = () => {
    const first = matching(files, state.filter)[0];
    state.cursor = first ? files.indexOf(first) : 0;
    state.offset = 0;
  };
  if (state.directory && parent(files[state.cursor]) !== state.directory) {
    state.cursor = files.findIndex(file => parent(file) === state.directory);
    state.offset = 0;
  }
  if (state.filter && !matching(files, state.filter).includes(files[state.cursor])) refocus();
  const key = (_, event) => {
    if (!accept || !event) return;
    if (state.editing && !event.ctrl) {
      if (event.name === "escape") { state.filter = ""; state.editing = false; }
      else if (event.name === "return" || event.name === "enter") state.editing = false;
      else if (event.name === "backspace") state.filter = [...state.filter].slice(0, -1).join("");
      else if (_ && !event.meta && !/[\x00-\x1f\x7f]/.test(_)) state.filter += _;
      refocus();
      draw();
      return;
    }
    if (event.sequence === "/" && !state.preview) {
      state.overview = false;
      state.directory = undefined;
      state.editing = true;
      state.filter = "";
      refocus();
      draw();
      return;
    }
    const take = accept;
    accept = null;
    take(event.ctrl && event.name === "c" ? "q" : event.name);
  };
  const draw = () => {
    const view = reviewPage(files, state, out.columns || 90, out.rows || 26);
    page = view.page;
    hunks = view.hunks;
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
    if (command === "home") state.offset = 0;
    if (command === "end") state.offset = Number.MAX_SAFE_INTEGER;
    if (command === "n") state.offset = hunks.find(line => line > state.offset) ?? state.offset;
    if (command === "p") state.offset = hunks.findLast(line => line < state.offset) ?? 0;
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
      if (command === "escape" && (state.filter || state.directory)) {
        state.filter = ""; state.directory = undefined; state.offset = 0; continue;
      }
      if (command === "q" || command === "escape") return "later";
      if (command === "c" && canRevise) return "chat";
      const { files: matches, rows } = scope(files, state);
      const focus = files[state.cursor];
      const index = state.overview ? rows.findIndex(row => row.path === parent(focus)) : rows.indexOf(focus);
      if (command === "left") {
        state.overview = true; state.directory = undefined; state.filter = ""; state.offset = 0;
      }
      if (command === "right" && state.overview && rows.length) {
        state.directory = parent(focus); state.overview = false; state.offset = 0;
      }
      if (rows.length && (command === "up" || command === "down")) {
        const row = rows[(index + (command === "up" ? -1 : 1) + rows.length) % rows.length];
        state.cursor = files.indexOf(state.overview ? row.members[0] : row);
        state.offset = 0;
      }
      scroll(command);
      if (matches.length && command === "r" && !state.overview) {
        if (!fingerprint(focus)) state.notice = "Complete text diff required.";
        else if (!state.reviewed.delete(focus.path)) state.reviewed.add(focus.path);
      }
      if (matches.length && command === "space") toggleBatch(state.overview ? rows[index].members : [focus], state);
      if (command === "a") toggleBatch(matches, state);
      if (command === "x") {
        if (state.filter || state.directory) { state.notice = "Clear filter with Esc before discarding all."; continue; }
        const decision = await confirm("Discard remaining files? Written files stay.", files.map(label).join("\n"));
        if (decision) return decision === true ? "discard" : "later";
        reset();
      }
      if (command !== "return" && command !== "enter") continue;
      if (!selected.size) { state.notice = "Select files with Space first."; continue; }
      state.notice = "Checking selection…";
      draw();
      let later = false;
      let writing = false;
      const result = await applyWithApproval(backend, { selector, paths: [...selected] }, async preview => {
        const plan = JSON.parse(preview.stdout);
        if (plan.plan !== token || !plan.approval_id) throw new Error("Proposal changed. Review again.");
        const detail = [`Target ${JSON.stringify(project)}`, ...plan.required.map(file => "Required  " + label(file)),
          ...plan.selected.map(label), "", preview.diff || "No text diff available."];
        const required = plan.required.length ? ` + ${plan.required.length} required` : "";
        const choice = await confirm(`Write ${plan.selected.length} selected${required} to project?`, detail.join("\n"));
        later = choice === "later";
        if (choice === true) { writing = true; state.notice = "Writing confirmed selection…"; draw(); }
        return choice === true;
      }).catch(async error => {
        if (writing) throw error;
        later = await confirm("Preview blocked · b to revise selection", error.message, false) === "later";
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
    context.saved = remember(files, state);
    input.off("keypress", key);
    out.off("resize", draw);
    input.setRawMode(raw);
    input.pause();
    out.write("\x1b[?25h\x1b[?1049l");
  }
}
