// The Changes workspace: what a session's agents changed, drawn the way Tekdek draws a system (Before | After, the Lift Deck, a
// structure map) beside the code they edited. It reads the extension's /changes, /change and /system routes under hooks.apiBase,
// and writes nothing. The routes are answered by `tekdek relay-ext serve`.
// Tekdek's rule holds here: the file tree never moves. Only what the flow needs lifts onto the deck.
// All text from T3, from agents' patches and from .tekdek artifacts goes through esc(): code is shown as text, never as markup.
// The page's CSP forbids inline styles, so markup carries no style attribute: bars are SVG rects, places are set through el.style.
// A Relay extension (Relay Extension Contract v1): loaded by the page as a script before client.js, it adds itself to
// RELAY_EXTENSIONS and client.js mounts it.
(function () {
  const esc = text => String(text ?? "").replace(/[&<>"']/g, c => "&#" + c.charCodeAt(0) + ";");
  const KINDS = ["new", "changed", "moved", "removed"]; // the change kinds a count names, in the order a summary says them
  const KIND = {new: {sym: "+", word: "new"}, changed: {sym: "~", word: "changed"}, moved: {sym: "→", word: "moved"}, removed: {sym: "−", word: "removed"}, unchanged: {sym: "·", word: "unchanged"}};
  const LEDGER = [["takes", "Takes"], ["requires", "Requires"], ["does", "Does"], ["onFail", "On fail"], ["returns", "Returns"], ["writes", "Writes"]];
  // The evidence a session's changes rest on, by the label the server gives it: the tone of its pill. A label it does not know is neutral.
  const TONE = {"Verified system diff": "emerald", "Attached system diff": "ice", "Reference flow": "ice", "Indexed structure": "ice", "Offline structural diff": "ice", "Recorded file edits": "silver"};
  const ORDER = ["diff", "flow", "struct_diff", "index"]; // the artifact a session opens on: the first valid one in this order
  const LEAD_ROLES = ["coordinator", "lead"]; // the roles that make a contributor the session's coordinator
  const DECK_KINDS = ["diff", "flow"]; // the artifacts that have steps, so a Before | After overview and a Lift Deck
  const KIND_TAG = {diff: "diff", flow: "flow", struct_diff: "struct", index: "index"}; // an artifact kind as the picker tags it
  const SYNC_MS = 10_000; // While another view is on show the Changes badge re-reads its count this often: edits land slowly.
  const SYMBOLS_MAX = 40; // A file card lists this many declarations: enough to recognise the file without drowning the map.
  const WIDE_PX = 1000; // the workspace's own width for three columns: tree 232, system 340 or more, code 420. Narrower (the HUD), one pane at a time
  const fmt = n => Number(n || 0).toLocaleString("en-US");
  const short = sha => esc(String(sha || "").slice(0, 7));
  const plural = (n, one, many = one + "s") => fmt(n) + " " + (n === 1 ? one : many);
  const idsOf = list => (list || []).map(c => (c && typeof c === "object" ? c.id : c)).filter(v => v != null).map(String);
  const dirOf = path => (String(path).includes("/") ? String(path).slice(0, String(path).lastIndexOf("/")) : "(root)");
  const baseOf = path => String(path).slice(String(path).lastIndexOf("/") + 1);
  const delta = (added, removed) => (added ? '<span class="tk-add">+' + fmt(added) + "</span>" : "") + (removed ? '<span class="tk-del">−' + fmt(removed) + "</span>" : "") || '<span class="tk-zero">±0</span>';
  const kindPill = (kind, text) => (KIND[kind] && kind !== "unchanged" ? '<span class="tk-kind" data-kind="' + kind + '"><b>' + KIND[kind].sym + "</b>" + esc(text || KIND[kind].word) + "</span>" : "");
  const spanText = span => (span && span.path ? span.path + (span.start ? ":" + span.start + (span.end && span.end !== span.start ? "–" + span.end : "") : "") : "");
  const movedText = step => (step.kind === "moved" && step.baseSpan?.path && step.headSpan?.path ? "moved from " + step.baseSpan.path + " to " + step.headSpan.path : "");
  const SKELETON = '<header class="tk-bar">'
    + '<div class="tk-line"><span class="tk-evidence"></span><span class="tk-artifact"></span><span class="tk-totals"></span><span class="tk-agents"></span><span class="tk-fill"></span>'
    + '<div class="tk-seg tk-panes" role="group" aria-label="Pane"><button type="button" data-pane="system">System</button><button type="button" data-pane="code">Code</button></div>'
    + '<button type="button" class="tk-btn tk-files-btn" data-files aria-expanded="false">Files</button></div></header>'
    + '<div class="tk-callout" role="note" hidden></div>'
    + '<nav class="tk-crumb" aria-label="Where you are"></nav>'
    + '<div class="tk-deck">'
    + '<aside class="tk-tree" aria-label="Changed files"><div class="tk-col-head"><span>Files</span><button type="button" class="tk-icon" data-tree-fold aria-label="Collapse the file tree">‹</button></div><div class="tk-tree-body" tabindex="-1"></div></aside>'
    + '<section class="tk-sys" aria-label="System"><div class="tk-sys-head"></div><div class="tk-sys-body" tabindex="-1"></div><div class="tk-play" hidden></div></section>'
    + '<section class="tk-code" aria-label="Code"><div class="tk-col-head tk-code-head"></div><div class="tk-code-body" tabindex="-1"></div></section>'
    + "</div>"
    + '<footer class="tk-foot"><span class="tk-coverage"></span><span class="tk-keys"><span><kbd>j</kbd><kbd>←</kbd>prev</span><span><kbd>k</kbd><kbd>→</kbd>next</span><span><kbd>h</kbd><kbd>l</kbd>cluster</span><span><kbd>space</kbd>open</span><span><kbd>↵</kbd>enter</span><span><kbd>f</kbd>full</span><span><kbd>a</kbd>agent</span><span><kbd>esc</kbd>back</span></span></footer>';

  // Mounts the workspace in `root`. `hooks` is the page: json(path) reads the board, apiBase is this extension's route prefix,
  // openT3(url), jumpTurn(n) shows a turn on the Depth map, exit() leaves Changes, count(n) puts the number of changed files
  // on the view switch.
  function mount(root, hooks) {
    const api = hooks.apiBase || "/ext/tekdek/api";
    root.classList.add("tk-workspace");
    root.innerHTML = SKELETON;
    root.tabIndex = -1;
    // The layout follows the workspace's width, not the window's: the session rail beside it may be open or not.
    const WIDE = {matches: true};
    new ResizeObserver(() => {
      const wide = root.clientWidth >= WIDE_PX || !root.clientWidth;
      root.dataset.layout = wide ? "wide" : "narrow";
      if (wide !== WIDE.matches) {
        WIDE.matches = wide;
        if (S.active) render();
      }
      if (S.active) queueTether();
    }).observe(root);
    const q = selector => root.querySelector(selector);
    const el = {evidence: q(".tk-evidence"), artifact: q(".tk-artifact"), totals: q(".tk-totals"), agents: q(".tk-agents"), callout: q(".tk-callout"), crumb: q(".tk-crumb"), deck: q(".tk-deck"),
      tree: q(".tk-tree-body"), sysHead: q(".tk-sys-head"), sys: q(".tk-sys-body"), play: q(".tk-play"), codeHead: q(".tk-code-head"), code: q(".tk-code-body"), coverage: q(".tk-coverage")};
    // `want` is a filter asked for before the changes were read: an agent by its ids, the coordinator, or a turn.
    // `step` is a place in system.steps, `cluster` a place in system.clusters. `view` says what the code column shows.
    const S = {active: false, session: "", seq: 0, changes: null, error: "", readAt: 0, artifactId: "", system: null, systemFor: "", sub: "overview",
      agent: "", turn: null, want: null, missingAgent: false, failedOpen: false, cluster: 0, open: -1, step: -1, file: "", view: "", code: null, codeFor: "",
      full: false, pane: "system", files: false, treeShut: false, shutDirs: new Set(), menu: "", showIdle: false, allSyms: new Set()};
    const html = new WeakMap(); // what each region holds: it is written again only when that changes, so focus and scroll hold
    const put = (node, text) => {
      if (html.get(node) === text) return;
      html.set(node, text);
      node.innerHTML = text;
    };

    // ---- Facts drawn from the payloads.
    const contributors = () => S.changes?.contributors || [];
    const byId = id => contributors().find(c => String(c.id) === String(id));
    const isLead = c => LEAD_ROLES.includes(c?.role);
    const edited = c => c.files > 0 || c.added > 0 || c.removed > 0; // an agent that only read (a verifier, a researcher) edited nothing
    const agentName = c => (isLead(c) ? "Coordinator" : c?.name);
    const hueOf = id => {
      const c = byId(id);
      return c ? (isLead(c) ? "lead" : String(c.hue ?? "none")) : "none";
    };
    const dots = ids => idsOf(ids).map(id => '<i class="tk-dot" data-hue="' + esc(hueOf(id)) + '" title="' + esc(byId(id)?.name || id) + '"></i>').join("");
    const agentOk = list => !S.agent || idsOf(list).includes(S.agent);
    const turnOk = turns => S.turn == null || (turns || []).map(Number).includes(S.turn);
    const fileOk = f => agentOk(f.contributors) && turnOk(f.turns);
    const artifact = () => (S.changes?.artifacts || []).find(a => a.id === S.artifactId) || null;
    const sys = () => (S.system && S.system.schemaStatus === "valid" && S.systemFor === S.artifactId ? S.system : null);
    const deckable = () => DECK_KINDS.includes(sys()?.kind);
    const steps = () => sys()?.steps || [];
    const clusters = () => sys()?.clusters || [];
    const fileRow = id => (S.changes?.files || []).find(f => f.id === id) || null;
    const flowPaths = () => new Set((sys()?.tree || []).filter(n => n.inFlow).map(n => n.path));
    // The session's recorded files that the artifact on show does not draw: nothing is hidden because a flow left it out.
    const otherFiles = () => {
      const outside = sys()?.outsideFlowFiles;
      if (Array.isArray(outside)) {
        const ids = new Set(outside);
        return (S.changes?.files || []).filter(f => ids.has(f.id));
      }
      const inFlow = flowPaths();
      return (S.changes?.files || []).filter(f => !inFlow.has(f.path) && !inFlow.has(f.displayPath));
    };
    const visibleFiles = () => (deckable() ? otherFiles() : S.changes?.files || []).filter(fileOk);
    const stepOf = i => steps()[i] || null;
    const clusterOfStep = s => {
      if (!s) return -1;
      const listKey = s.side === "before" ? "beforeSteps" : "afterSteps";
      const byRun = clusters().findIndex(c => Array.isArray(c[listKey]) && c[listKey].includes(s.index));
      return byRun >= 0 ? byRun : clusters().findIndex(c => c.key === s.clusterKey);
    };
    const visitSteps = (c, key) => {
      if (Array.isArray(c?.afterSteps) && c.afterSteps.length) {
        const allow = new Set(c.afterSteps);
        return steps().map((s, i) => [s, i]).filter(([s]) => allow.has(s.index));
      }
      return steps().map((s, i) => [s, i]).filter(([s]) => s.clusterKey === key);
    };
    const clusterSteps = key => steps().map((s, i) => [s, i]).filter(([s]) => s.clusterKey === key);
    // A slot names a step by itself, by its index, or by its id: the server may send any of the three.
    const slotStep = (ref, side) => {
      if (ref == null) return null;
      const pool = side === "before" ? (sys()?.beforeSteps?.length ? sys().beforeSteps : sys()?.removedSteps || []) : steps();
      if (typeof ref === "number") return pool.find(s => s.index === ref) || null;
      if (typeof ref === "string") return pool.find(s => s.id === ref) || null;
      return {...(pool.find(s => (ref.id && s.id === ref.id) || (ref.index != null && s.index === ref.index && (s.side || side) === (ref.side || side))) || {}), ...ref};
    };

    // ---- Reading.
    async function loadChanges(force) {
      const key = S.session, seq = ++S.seq;
      if (!key) return;
      try {
        const data = await hooks.json(api + "/changes?session=" + encodeURIComponent(key));
        if (seq !== S.seq || key !== S.session) return;
        const fresh = force || !S.changes || S.changes.revision !== data.revision || S.changes.sessionKey !== data.sessionKey || S.error;
        S.changes = data;
        S.error = "";
        S.readAt = Date.now();
        hooks.count(data.totals?.files || 0);
        if (!fresh || !S.active) return;
        pickArtifact();
        resolveWant();
        await loadSystem();
        if (!S.view && !deckable()) {
          const list = visibleFiles();
          const first = list.find(f => (f.added || 0) + (f.removed || 0) > 0) || list[0];
          if (first) {
            S.file = first.id;
            S.view = "file";
          }
        }
        if (S.view === "file" && S.file) loadCode(S.file);
        render();
      } catch (error) {
        if (seq !== S.seq) return;
        S.error = error.missing ? "This board serves no change record for the session. Relay may need an update." : error.message;
        hooks.count(0);
        if (S.active) render();
      }
    }
    // The artifact a session opens on: the one the reader chose, else the highest-trust valid artifact, else one that needs a newer schema.
    const artRank = a => {
      const k = ORDER.indexOf(a.kind);
      const trust = a.kind === "diff" ? (a.commitMatch === "verified" ? 0 : a.source === "attachment" ? 1 : 2) : 3;
      return trust * 10 + (k < 0 ? 9 : k);
    };
    function pickArtifact() {
      const list = S.changes?.artifacts || [];
      if (list.some(a => a.id === S.artifactId)) return;
      const valid = list.filter(a => a.schemaStatus === "valid").sort((a, b) => artRank(a) - artRank(b));
      // An invalid artifact is still picked when it is the only kind there is: its pill and callout say why it cannot be drawn.
      S.artifactId = (valid[0] || list.find(a => a.schemaStatus === "stale_schema") || list[0] || {}).id || "";
    }
    async function loadSystem() {
      const a = artifact(), key = a ? a.id + "@" + S.changes.revision : "";
      if (!a) {
        S.system = null;
        S.systemFor = "";
        return;
      }
      if (S.systemKey === key) return;
      try {
        const data = await hooks.json(api + "/system?session=" + encodeURIComponent(S.session) + "&artifact=" + encodeURIComponent(a.id));
        if (artifact()?.id !== a.id) return;
        const first = S.systemFor !== a.id;
        S.system = data;
        S.systemFor = a.id;
        S.systemKey = key;
        if (first) startArtifact();
      } catch (error) {
        if (artifact()?.id !== a.id) return; // a late failure for one artifact must not overwrite the one the reader moved to
        S.system = {schemaStatus: "invalid", schemaNote: error.message};
        S.systemFor = a.id;
        S.systemKey = key;
      }
    }
    // A diff opens on its overview at its first changed cluster, with that cluster's entry step pre-selected in Code.
    // A flow has no Before side: it opens on the deck at its first step.
    function startArtifact() {
      const s = sys();
      S.open = -1;
      S.step = -1;
      S.sub = s?.kind === "flow" ? "deck" : "overview";
      S.cluster = Math.max(0, clusters().findIndex(c => c.changed));
      if (s?.kind === "flow" && steps().length) return goStep(0, false);
      if (s?.kind === "diff" && steps().length) {
        const c = clusters()[S.cluster];
        const entry = c ? steps().findIndex(x => x.index === c.entryStep) : 0;
        const pick = entry >= 0 ? entry : 0;
        S.step = pick;
        S.view = "step";
      }
    }
    // One file's recorded edits, a page at a time. A revision that moved on while the reader looked is read again, once.
    async function loadCode(id, cursor = 0, retried = false) {
      const c = S.changes;
      if (!c || !id) return;
      const key = id + "@" + c.revision;
      if (!cursor && S.codeFor === key && S.code && !S.code.error) return renderCode();
      S.codeFor = key;
      if (!cursor) S.code = {loading: true, id};
      renderCode();
      try {
        const data = await hooks.json(api + "/change?session=" + encodeURIComponent(S.session) + "&revision=" + encodeURIComponent(c.revision) + "&id=" + encodeURIComponent(id) + (cursor ? "&cursor=" + cursor : ""));
        if (S.codeFor !== key) return;
        if (data.staleRevision && !retried) {
          await loadChanges(true);
          return loadCode(id, 0, true);
        }
        S.code = cursor && S.code?.edits ? {...data, edits: [...S.code.edits, ...data.edits]} : data;
      } catch (error) {
        if (S.codeFor !== key) return;
        S.code = {error: error.missing ? "This file has no recorded edits at this revision." : error.message, id};
      }
      renderCode();
    }

    // ---- Filters.
    // The agent a card or a drawer asked for, found among the contributors by its id, its thread or its T3 link. Names are not matched.
    function resolveWant() {
      const w = S.want;
      if (!w || !S.changes) return;
      S.want = null;
      if (w.turn != null) S.turn = Number(w.turn);
      if (!w.lead && !w.id && !w.threadId && !w.t3Url) return;
      const found = contributors().find(c => (w.lead ? isLead(c) : [w.id, w.id && "a:" + w.id, w.id && String(w.id).replace(/^a:/, "")].includes(String(c.id)) || (w.threadId && c.threadId === w.threadId) || (w.t3Url && c.t3Url === w.t3Url)));
      S.agent = found ? String(found.id) : "";
      S.missingAgent = !found;
    }
    function setAgent(id) {
      S.agent = id;
      S.missingAgent = false;
      render();
    }
    function cycleAgent() {
      const order = ["", ...agentOrder().filter(edited).map(c => String(c.id))];
      setAgent(order[(order.indexOf(S.agent) + 1) % order.length]);
      hooks.announce?.(S.agent ? "Showing changes by " + (byId(S.agent)?.name || S.agent) : "Showing changes by every agent");
    }
    // The coordinator first, then the agents that changed the most lines.
    const agentOrder = () => [...contributors()].sort((a, b) => isLead(b) - isLead(a) || (b.added || 0) + (b.removed || 0) - (a.added || 0) - (a.removed || 0));

    // ---- Moving.
    function goStep(i, draw = true) {
      const s = stepOf(i);
      if (!s) return;
      S.step = i;
      S.cluster = Math.max(0, clusterOfStep(s));
      S.view = "step";
      S.sub = "deck";
      if (draw) render();
    }
    function goFile(id, toCode) {
      if (!id) return;
      S.file = id;
      S.view = "file";
      S.files = false;
      if (toCode) S.pane = "code";
      loadCode(id);
      render();
    }
    function enterCluster(i) {
      const c = clusters()[i];
      if (!c) return;
      if (!c.afterSteps?.length) {
        const rem = (sys()?.removedSteps || []).find(x => (c.beforeSteps || []).includes(x.index));
        if (rem) {
          Object.assign(S, {sub: "deck", view: "removed", removedId: rem.id, cluster: i});
          return render();
        }
        // Before-only cluster whose step survived under another After cluster: open that paired After step!
        const firstBefore = (sys()?.beforeSteps || []).find(x => (c.beforeSteps || []).includes(x.index) && x.afterStepId);
        if (firstBefore) {
          const pairedIdx = steps().findIndex(x => x.id === firstBefore.afterStepId);
          if (pairedIdx >= 0) return goStep(pairedIdx);
        }
      }
      const entry = steps().findIndex(s => s.index === c.entryStep);
      const own = clusterSteps(c.key);
      goStep(entry >= 0 ? entry : own.length ? own[0][1] : -1);
      if (entry < 0 && !own.length) {
        S.cluster = i;
        render();
      }
    }
    function moveCluster(by) {
      const n = clusters().length;
      if (!n) return;
      if (S.sub === "deck" && S.step >= 0) {
        // The deck goes to the first step of the next section, where the cluster changes.
        const list = steps(), here = list[S.step]?.clusterKey;
        if (by > 0) {
          const next = list.findIndex((s, i) => i > S.step && s.clusterKey !== here);
          if (next >= 0) goStep(next);
        } else {
          let i = S.step;
          while (i > 0 && list[i - 1].clusterKey === here) i--;
          if (i > 0) {
            const before = list[i - 1].clusterKey;
            let j = i - 1;
            while (j > 0 && list[j - 1].clusterKey === before) j--;
            goStep(j);
          }
        }
        return;
      }
      S.cluster = Math.max(0, Math.min(n - 1, S.cluster + by));
      render();
      el.sys.querySelector('[data-cluster="' + S.cluster + '"]')?.scrollIntoView({block: "nearest"});
    }
    function moveFile(by) {
      const list = visibleFiles();
      if (!list.length) return;
      const at = list.findIndex(f => f.id === S.file);
      goFile(list[(at + by + list.length) % list.length]?.id || list[0].id, false);
      el.tree.querySelector('[data-file="' + CSS.escape(S.file) + '"]')?.scrollIntoView({block: "nearest"});
    }
    function moveEdit(by) {
      const heads = [...el.code.querySelectorAll(".tk-edit")], top = el.code.scrollTop;
      const next = by > 0 ? heads.find(h => h.offsetTop > top + 4) : heads.reverse().find(h => h.offsetTop < top - 4);
      if (next) el.code.scrollTo({top: next.offsetTop - 4, behavior: "smooth"});
    }

    // ---- Drawing.
    function render() {
      if (!S.active) return;
      // The workspace's own state goes in data-tk-*: the data-* names of its buttons would otherwise match it in closest().
      root.dataset.tkPane = S.pane;
      root.toggleAttribute("data-tk-full", S.full);
      root.toggleAttribute("data-tk-files", S.files);
      root.toggleAttribute("data-tk-tree-shut", S.treeShut);
      if (S.error || !S.changes) {
        put(el.evidence, "");
        put(el.artifact, "");
        put(el.totals, "");
        put(el.agents, "");
        el.callout.hidden = true;
        put(el.crumb, "");
        put(el.tree, "");
        put(el.sysHead, "");
        el.play.hidden = true;
        put(el.sys, '<div class="tk-empty"><b>' + (S.error ? "Changes are not available" : "Reading changes…") + "</b>" + (S.error ? "<span>" + esc(S.error) + "</span>" : "") + "</div>");
        put(el.codeHead, "");
        put(el.code, "");
        put(el.coverage, "");
        return;
      }
      renderBar();
      renderTree();
      renderSystem();
      renderCode();
      renderCrumb();
    }

    // A menu in the bar: its trigger, and while open its items. The items are buttons, so Enter and Space work on their own.
    const menu = (name, label, trigger, items) => '<span class="tk-menu-wrap">' + trigger + (S.menu === name ? '<div class="tk-pop" role="menu" aria-label="' + label + '" data-testid="' + name + '-menu">' + items + "</div>" : "") + "</span>";
    // An artifact's evidence in a word, and its tone.
    const tierOf = x => (x.schemaStatus === "stale_schema" ? ["Stale", "amber"] : x.schemaStatus !== "valid" ? ["Invalid", "verm"]
      : x.kind === "diff" ? (x.commitMatch === "verified" ? ["Verified", "emerald"] : x.source === "attachment" ? ["Attached", "ice"] : ["Reference", "ice"])
      : x.kind === "flow" ? ["Reference", "ice"] : x.kind === "struct_diff" ? ["Struct diff", "ice"] : ["Index", "ice"]);
    function artifactLabel(a) {
      if (!a) return S.changes?.evidenceLabel || "Recorded file edits";
      if (a.schemaStatus === "stale_schema") return "Stale schema";
      if (a.schemaStatus !== "valid") return "Invalid artifact";
      if (S.systemFor === a.id && S.system?.referenceLabel) return S.system.referenceLabel;
      if (a.kind === "diff") return a.commitMatch === "verified" ? "Verified system diff" : a.source === "attachment" ? "Attached system diff" : "Reference flow";
      if (a.kind === "flow") return "Reference flow";
      if (a.kind === "struct_diff") return "Offline structural diff";
      return "Indexed structure";
    }
    function renderBar() {
      const c = S.changes, a = artifact(), t = c.totals || {};
      const bad = a && a.schemaStatus !== "valid";
      const label = artifactLabel(a);
      const tone = a?.schemaStatus === "stale_schema" ? "amber" : bad ? "verm" : TONE[label] || "silver";
      put(el.evidence, '<span class="tk-pill" data-tone="' + tone + '" data-testid="changes-evidence">' + esc(label) + "</span>");
      const list = c.artifacts || [];
      const multiWt = (c.worktrees || []).length > 1;
      const kindTag = x => '<span class="tk-tag">' + esc(KIND_TAG[x.kind] || x.kind) + "</span>";
      const artRow = x => {
        const [tier, tierTone] = tierOf(x), n = x.schemaStatus !== "valid" ? 0 : DECK_KINDS.includes(x.kind) ? x.counts?.stepsAfter : x.counts?.nodes;
        const wt = multiWt && x.worktreeId ? worktreeLabel(x.worktreeId) : "";
        return '<button type="button" class="tk-mi" role="menuitemradio" aria-checked="' + (x.id === S.artifactId) + '" data-pick-artifact="' + esc(x.id) + '"><span class="tk-check" aria-hidden="true">✓</span>'
          + '<span class="tk-mi-name"><span>' + esc(x.name) + "</span>" + (wt ? '<span class="tk-mi-sub">' + esc(wt) + "</span>" : "") + "</span>"
          + '<span class="tk-mi-meta"><span class="tk-tier" data-tone="' + tierTone + '">' + tier + "</span>" + (n ? '<span class="tk-n">' + plural(n, DECK_KINDS.includes(x.kind) ? "step" : "symbol") + "</span>" : "") + "</span></button>";
      };
      const pick = list.length > 1
        ? menu("artifact", "Artifacts", '<button type="button" class="tk-trigger" data-menu="artifact" data-testid="artifact-picker" aria-haspopup="menu" aria-expanded="' + (S.menu === "artifact") + '" title="' + esc(a?.source || a?.name || "") + '"><span class="tk-art-name">' + esc(a?.name || "Pick an artifact") + "</span>" + (a ? kindTag(a) : "") + '<span class="tk-caret" aria-hidden="true">⌄</span></button>', list.map(artRow).join(""))
        : a ? '<span class="tk-art-one" title="' + esc(a.source || a.name) + '"><span class="tk-art-name">' + esc(a.name) + "</span>" + kindTag(a) + "</span>" : "";
      const range = a && (a.baseCommit || a.headCommit) ? '<span class="tk-range" data-match="' + esc(a.commitMatch || "") + '" title="' + esc(a.commitMatch === "verified" ? "Verified by tekdek diff verify when frozen" : a.commitMatch === "head_only" ? "Head commit matches the worktree" : "Artifact commit range") + '">' + (a.baseCommit ? short(a.baseCommit) + " → " : "") + short(a.headCommit) + "</span>" : "";
      put(el.artifact, pick + range);
      const failed = c.failedFiles?.length || 0;
      put(el.totals, '<span class="tk-sum">' + delta(t.added, t.removed) + '<span class="tk-sep">·</span>' + plural(t.files || 0, "file") + '<span class="tk-sep tk-edits">·</span><span class="tk-edits">' + plural(t.edits || 0, "edit") + "</span></span>"
        + (failed ? '<button type="button" class="tk-pill tk-failed" data-tone="verm" data-failed aria-pressed="' + S.failedOpen + '">Failed (' + failed + ")</button>" : ""));
      // The agent filter: one trigger, the agents in a menu. Agents that only read stay folded away until asked for.
      const order = agentOrder(), active = order.filter(edited), idle = order.filter(x => !edited(x)), on = byId(S.agent);
      const agentRow = x => '<button type="button" class="tk-mi" role="menuitemradio" aria-checked="' + (S.agent === String(x.id)) + '" data-agent="' + esc(String(x.id)) + '" data-hue="' + esc(hueOf(x.id)) + '"><span class="tk-check" aria-hidden="true">✓</span><i class="tk-dot"></i>'
        + '<span class="tk-mi-name"><span>' + esc(agentName(x)) + '</span></span><span class="tk-mi-meta">' + (edited(x) ? '<span class="tk-n">' + plural(x.files || 0, "file") + "</span>" + delta(x.added, x.removed) : '<span class="tk-n">read only</span>') + "</span></button>";
      const showIdle = S.showIdle || idle.includes(on);
      const items = '<button type="button" class="tk-mi" role="menuitemradio" aria-checked="' + !S.agent + '" data-agent=""><span class="tk-check" aria-hidden="true">✓</span><span class="tk-mi-name"><span>All agents</span></span></button>'
        + (active.length ? '<div class="tk-mi-sep" role="separator"></div>' + active.map(agentRow).join("") : "")
        + (idle.length ? '<div class="tk-mi-sep" role="separator"></div><button type="button" class="tk-mi tk-mi-more" role="menuitem" data-show-idle aria-expanded="' + showIdle + '"><span class="tk-check" aria-hidden="true">' + (showIdle ? "⌄" : "›") + "</span>" + (showIdle ? "Hide " : "Show ") + plural(idle.length, "read-only agent") + "</button>" + (showIdle ? idle.map(agentRow).join("") : "") : "");
      const face = on ? '<i class="tk-dot" data-hue="' + esc(hueOf(on.id)) + '"></i><span class="tk-art-name">' + esc(agentName(on)) + "</span>" : "Agents<span class=\"tk-n\">· " + fmt(active.length) + " edited</span>";
      put(el.agents, (order.length ? menu("agent-filter", "Filter by agent", '<button type="button" class="tk-trigger' + (on ? " is-on" : "") + '" data-menu="agent-filter" data-testid="agent-filter-trigger" aria-haspopup="menu" aria-expanded="' + (S.menu === "agent-filter") + '" aria-label="' + esc(on ? "Showing changes by " + agentName(on) + ". Change the agent filter" : "Filter by agent") + '">' + face + '<span class="tk-caret" aria-hidden="true">⌄</span></button>'
          + (on ? '<button type="button" class="tk-icon tk-clear" data-agent="" aria-label="Clear the agent filter">×</button>' : ""), items) : "")
        + (S.turn != null ? '<button type="button" class="tk-chip tk-turn-filter" data-clear-turn aria-label="Clear the turn filter">Turn ' + esc(S.turn) + ' <b aria-hidden="true">×</b></button>' : "")
        + (S.missingAgent ? '<span class="tk-note">That agent has no recorded edits in this session.</span>' : ""));
      // An open menu that would run past the workspace's right edge opens leftward instead.
      const pop = root.querySelector(".tk-pop:not([data-flip])");
      if (pop && pop.getBoundingClientRect().right > root.getBoundingClientRect().right) pop.toggleAttribute("data-flip", true);
      // A stale or invalid artifact says why it cannot be drawn, and the reader keeps every recorded edit.
      const noteText = (S.systemFor === a?.id && S.system?.schemaNote) || a?.schemaNote || "";
      const why = bad ? (noteText || (S.systemFor === a.id && S.system?.foundSchema != null ? "This artifact was written with Tekdek schema " + S.system.foundSchema + ". Relay reads schema " + S.system.expectedSchema + "." : "This artifact cannot be read.")) : "";
      el.callout.hidden = !bad;
      put(el.callout, bad ? '<b>' + esc(a.name) + " cannot be drawn</b><span>" + esc(why) + (a.schemaStatus === "stale_schema" ? " Re-export it with the current Tekdek to see the system." : "") + " Every recorded file edit is still below.</span>" : "");
      const cov = c.coverage || {};
      const facts = [cov.appliedEdits != null ? plural(cov.appliedEdits, "applied edit") : "", cov.failedEdits ? plural(cov.failedEdits, "failed edit") : "", cov.multiFileRows ? plural(cov.multiFileRows, "multi-file row") : "", cov.writeOnlyRows ? plural(cov.writeOnlyRows, "whole-file write") : "", cov.missingRunId ? cov.missingRunId + " without a run" : ""].filter(Boolean).join(" · ");
      put(el.coverage, '<span title="' + esc(facts) + '">' + esc(cov.label || "Recorded file edits · shell commands untracked") + "</span>");
    }

    // The tree. A directory is a fold of its files. With a flow on show its files come first and never move; the session's other
    // edited files stand below them, so nothing is hidden.
    function renderTree() {
      const s = sys(), parts = [];
      const statusOf = f => f.changeKind || (f.writeOnly && !f.removed ? "new" : "changed");
      const fileLi = (f, opts) => {
        const id = f.fileRowId ?? f.id, kind = statusOf(f), sel = (S.view === "file" && id && S.file === id) || (S.view === "step" && stepOf(S.step)?.path === f.path);
        const dim = !agentOk(f.contributors) || (opts.turns && !turnOk(f.turns));
        return '<li><button type="button" class="tk-file' + (sel ? " is-sel" : "") + (dim ? " is-dim" : "") + (opts.flow && !f.touchedBySession ? " is-quiet" : "") + '" data-file="' + esc(id || "") + '" data-path="' + esc(f.path) + '" title="' + esc(f.displayPath || f.path) + '">'
          + '<span class="tk-st" data-kind="' + esc(kind) + '" aria-label="' + esc(KIND[kind]?.word || kind) + '">' + esc(KIND[kind]?.sym || "·") + "</span>"
          + '<span class="tk-fname">' + esc(baseOf(f.displayPath || f.path)) + "</span>"
          + '<span class="tk-dots">' + dots(f.contributors) + "</span>"
          + '<span class="tk-fd">' + (f.added || f.removed ? delta(f.added, f.removed) : "") + "</span></button></li>";
      };
      const group = (title, files, opts) => {
        if (!files.length) return "";
        const dirs = new Map();
        for (const f of files) {
          const wt = opts.worktree && worktreeLabel(f.worktreeId);
          const d = (wt ? wt + " · " : "") + dirOf(f.displayPath || f.path);
          if (!dirs.has(d)) dirs.set(d, []);
          dirs.get(d).push(f);
        }
        return '<section class="tk-group"><h3 class="tk-group-h"><span>' + esc(title) + '</span><span class="tk-n">' + files.length + "</span></h3>"
          + [...dirs].map(([d, list]) => {
            const shut = S.shutDirs.has(title + "\n" + d);
            return '<div class="tk-dir' + (shut ? " is-shut" : "") + '"><button type="button" class="tk-dir-h" data-dir="' + esc(title + "\n" + d) + '" aria-expanded="' + !shut + '"><span class="tk-chev" aria-hidden="true">›</span><span class="tk-dname">' + esc(d) + '</span><span class="tk-n">' + list.length + "</span></button>"
              + (shut ? "" : '<ul class="tk-files">' + list.map(f => fileLi(f, opts)).join("") + "</ul>") + "</div>";
          }).join("") + "</section>";
      };
      const multi = (S.changes.worktrees || []).length > 1;
      if (deckable() && s.tree) {
        parts.push(group(s.kind === "diff" ? "In the flow" : "Flow files", s.tree.filter(n => n.inFlow), {flow: true}));
        parts.push(group("Other changed files", otherFiles().filter(fileOk), {turns: true, worktree: multi}));
      } else {
        parts.push(group("Changed files", (S.changes.files || []).filter(fileOk), {turns: true, worktree: multi}));
      }
      if (S.failedOpen && S.changes.failedFiles?.length) {
        parts.push('<section class="tk-group tk-failed-group"><h3 class="tk-group-h"><span>Failed edits</span><span class="tk-n">' + S.changes.failedFiles.length + '</span></h3><ul class="tk-files">'
          + S.changes.failedFiles.filter(f => agentOk([f.contributor]) && (S.turn == null || Number(f.turn) === S.turn)).map(f => '<li class="tk-fail-row" title="' + esc(f.reason || "") + '"><span class="tk-st" data-kind="removed" aria-label="failed">✕</span><span class="tk-fname">' + esc(baseOf(f.displayPath || f.path)) + '</span><span class="tk-dots">' + dots([f.contributor]) + '</span><span class="tk-fd">' + (f.turn != null ? "T" + esc(f.turn) : "") + '</span><span class="tk-reason">' + esc(f.reason || "") + "</span></li>").join("") + "</ul></section>");
      }
      const out = parts.join("");
      put(el.tree, out || '<p class="tk-quiet">' + (S.agent || S.turn != null ? "No file matches this filter." : "No file edits recorded yet.") + "</p>");
    }
    const worktreeLabel = id => (S.changes.worktrees || []).find(w => w.id === id)?.label || "";

    function renderSystem() {
      const s = sys(), a = artifact();
      el.play.hidden = true;
      if (deckable()) {
        const sum = s.summary || {}, counts = sum.counts || {};
        const seg = s.kind === "diff" ? '<div class="tk-seg" role="group" aria-label="System view"><button type="button" data-sub="overview" aria-pressed="' + (S.sub === "overview") + '">Before | After</button><button type="button" data-sub="deck" aria-pressed="' + (S.sub === "deck") + '">Lift Deck</button></div>' : '<span class="tk-label">Flow</span>';
        const said = s.kind === "diff"
          ? "<b>" + plural(sum.beforeSteps || 0, "step") + " " + (sum.beforeSteps === sum.afterSteps ? "stay" : "became") + " " + fmt(sum.afterSteps || 0) + "</b>" + KINDS.filter(k => counts[k]).map(k => '<span class="tk-sep">·</span><span class="tk-k" data-kind="' + k + '">' + KIND[k].sym + counts[k] + " " + KIND[k].word + "</span>").join("") + (sum.added || sum.removed ? '<span class="tk-sep">·</span>' + delta(sum.added, sum.removed) : "")
          : "<b>" + plural(steps().length, "step") + "</b>" + (s.behavior || a?.behavior ? '<span class="tk-sep">·</span><span>' + esc(s.behavior || a.behavior) + "</span>" : "") + (s.referenceLabel ? '<span class="tk-sep">·</span><span class="tk-ref">' + esc(s.referenceLabel) + "</span>" : "");
        put(el.sysHead, seg + '<p class="tk-said">' + said + "</p>");
        if (s.kind === "diff" && S.sub === "overview") return put(el.sys, overviewHtml());
        put(el.sys, deckHtml());
        el.play.hidden = false;
        put(el.play, playHtml());
        queueTether();
        return;
      }
      if (s && (s.kind === "index" || s.kind === "struct_diff")) {
        put(el.sysHead, '<span class="tk-label">' + (s.kind === "struct_diff" ? "Structure diff" : "Structure") + '</span><p class="tk-said"><b>Declarations &amp; containment only</b>' + (s.referenceLabel ? '<span class="tk-sep">·</span><span class="tk-ref">' + esc(s.referenceLabel) + "</span>" : "") + (s.baseCommit || s.headCommit ? '<span class="tk-sep">·</span><span class="tk-mono">' + (s.baseCommit ? short(s.baseCommit) + " → " : "") + short(s.headCommit) + "</span>" : "") + "</p>");
        return put(el.sys, structureHtml(s));
      }
      put(el.sysHead, '<span class="tk-label">System impact</span><p class="tk-said"><b>From recorded file edits</b>' + (a && a.schemaStatus === "stale_schema" ? '<span class="tk-sep">·</span><span class="tk-k" data-kind="changed">artifact needs a newer schema</span>' : a && a.schemaStatus !== "valid" ? '<span class="tk-sep">·</span><span class="tk-k" data-kind="removed">artifact is invalid</span>' : "") + "</p>");
      put(el.sys, impactHtml());
    }

    // Before | After: the clusters of each side, aligned by row. The flow runs down each side; the numbers stand at right.
    function overviewHtml() {
      const list = clusters();
      if (!list.length) return '<div class="tk-empty"><b>No clusters</b><span>The diff has no steps to align.</span></div>';
      const span = side => {
        const at = list.map((c, i) => ((side === "before" ? c.beforeLabel : c.afterLabel) ? i : -1)).filter(i => i >= 0);
        return {first: at[0] ?? -1, last: at.at(-1) ?? -1};
      };
      const sides = {before: span("before"), after: span("after")};
      const cell = (c, i, side) => {
        const label = side === "before" ? c.beforeLabel : c.afterLabel, sp = sides[side];
        const spine = (i > sp.first && i <= sp.last ? " sp-top" : "") + (i >= sp.first && i < sp.last ? " sp-bot" : "");
        if (!label) return '<div class="tk-cell' + spine + '" data-side="' + side + '"><div class="tk-cl tk-cl-none">' + (side === "before" ? "No cluster before" : "No cluster after") + "</div></div>";
        const note = c.authoredNotes?.[side];
        const run = side === "after" ? (Array.isArray(c.afterSteps) ? c.afterSteps.length : clusterSteps(c.key).length) : (Array.isArray(c.beforeSteps) ? c.beforeSteps.length : (c.slots || []).filter(x => x.before != null).length);
        return '<div class="tk-cell' + spine + '" data-side="' + side + '"><div class="tk-cl' + (i === S.cluster ? " is-sel" : "") + (i === S.open ? " is-open" : "") + (agentOk(c.contributors) ? "" : " is-dim") + '" data-cluster="' + i + '" role="button" tabindex="0" aria-label="' + esc(label + ". Enter opens the deck. Space opens the cluster.") + '">'
          + '<span class="tk-cl-name">' + esc(label) + (side === "after" && c.continues ? '<i class="tk-cont"> · continues</i>' : "") + "</span>"
          + '<span class="tk-cl-meta">' + (run ? '<span class="tk-cl-n">' + plural(run, "step") + "</span>" : "")
          + (side === "after" ? '<span class="tk-dots">' + dots(c.contributors) + "</span>" : "")
          + (note ? '<span class="tk-note-badge" title="' + esc(note) + '">Note</span>' : "") + "</span>"
          + '<button type="button" class="tk-chev-btn" data-toggle="' + i + '" aria-expanded="' + (i === S.open) + '" aria-label="' + (i === S.open ? "Close " : "Open ") + esc(label) + '">' + (i === S.open ? "⌄" : "›") + "</button></div>"
          + (i === S.open ? slotsHtml(c, side) : "") + "</div>";
      };
      const stats = (c, i) => '<div class="tk-cell tk-stats">' + (c.changed ? KINDS.filter(k => c.counts?.[k]).map(k => '<span class="tk-k" data-kind="' + k + '">' + KIND[k].sym + c.counts[k] + " " + KIND[k].word + "</span>").join("") + (c.added || c.removed ? '<span class="tk-ln">' + delta(c.added, c.removed) + "</span>" : "") : '<span class="tk-quiet">unchanged</span>')
        + (c.authoredNotes?.before || c.authoredNotes?.after ? '<span class="tk-authored" title="' + esc([c.authoredNotes.before && "Before: " + c.authoredNotes.before, c.authoredNotes.after && "Now: " + c.authoredNotes.after].filter(Boolean).join("\n")) + '">Authored note</span>' : "") + "</div>";
      const sel = list[S.cluster], note = sel && (sel.authoredNotes?.after || sel.authoredNotes?.before);
      return '<div class="tk-ba"><div class="tk-ba-head"><span>Before</span><span></span><span>After</span><span></span></div>'
        + list.map((c, i) => '<div class="tk-ba-row' + (i === S.open ? " is-open" : "") + '">' + cell(c, i, "before") + '<div class="tk-gut" aria-hidden="true">' + (c.beforeLabel && c.afterLabel ? '<i class="tk-gut-line' + (c.changed ? " is-changed" : "") + '"></i>' : "") + "</div>" + cell(c, i, "after") + stats(c, i) + "</div>").join("")
        + "</div>" + (note ? '<p class="tk-cl-note"><b>' + esc(sel.afterLabel || sel.beforeLabel) + "</b> " + esc(note) + "</p>" : "");
    }
    // An open cluster: its steps on both sides, one slot a line. A step that is new or removed has an empty slot across from it.
    function slotsHtml(c, side) {
      const slots = c.slots?.length ? c.slots : clusterSteps(c.key).map(([s]) => ({before: s.kind === "new" ? null : s, after: s}));
      return '<ol class="tk-slots">' + slots.map(slot => {
        const s = slotStep(slot[side], side);
        if (!s) return '<li class="tk-slot-empty" aria-hidden="true"></li>';
        // A Before step opens the After step it became (even if it moved to another cluster). A removed one opens its own diff.
        const target = side === "after" ? s : slotStep(slot.after, "after") || (s.afterStepId ? steps().find(x => x.id === s.afterStepId) || null : null);
        const i = target ? steps().findIndex(x => x.id === target.id) : -1;
        const kind = s.kind || target?.kind || "unchanged";
        return '<li><button type="button" class="tk-sn' + (i >= 0 && i === S.step ? " is-cur" : "") + (agentOk(s.contributors) ? "" : " is-dim") + '" data-kind="' + esc(kind) + '"' + (i >= 0 ? ' data-step="' + i + '"' : ' data-removed="' + esc(s.id || "") + '" data-cluster-entry="' + clusters().indexOf(c) + '"') + ">"
          + '<span class="tk-sn-i">' + esc(s.index ?? "") + '</span><span class="tk-sn-t">' + esc(s.title || s.fnName || "") + "</span>"
          + (side === "after" || kind === "removed" ? '<span class="tk-sn-d">' + (s.added || s.removed ? delta(s.added, s.removed) : "") + "</span>" : "")
          + (movedText(s) ? '<span class="tk-sn-m">' + esc(movedText(s)) + "</span>" : "") + "</button></li>";
      }).join("") + "</ol>";
    }

    // The Lift Deck: the current file's functions in a box on the dot grid, the current cluster lifted onto a deck beside it, and a
    // hairline from the step on the deck to its function's slot in the file.
    function deckHtml() {
      const removed = S.view === "removed" ? (sys()?.removedSteps || []).find(x => x.id === S.removedId) || null : null;
      const s = removed || stepOf(S.step);
      if (!s) return '<div class="tk-empty"><b>Pick a step</b><span>Choose a cluster in Before | After, or a step below.</span></div>';
      const c = clusters()[clusterOfStep(s)] || {label: s.clusterLabel || "No cluster"};
      if (removed) {
        const allow = new Set(Array.isArray(c.beforeSteps) ? c.beforeSteps : [removed.index]);
        const remList = (sys()?.removedSteps || []).filter(x => allow.has(x.index));
        const deckList = remList.length ? remList : [removed];
        return '<div class="tk-canvas"><svg class="tk-tether" aria-hidden="true"></svg>'
          + '<div class="tk-filebox"><header><span class="tk-st" data-kind="removed">−</span><b title="' + esc(removed.path) + '">' + esc(baseOf(removed.path || "")) + '</b><span class="tk-dir-small">' + esc(dirOf(removed.path || "")) + "</span></header>"
          + '<ol class="tk-fns"><li><button type="button" class="tk-fn is-cur" data-fn-slot="' + esc(removed.fnName || removed.title) + '"><span>' + esc(removed.fnName || removed.title) + '</span><span class="tk-fn-k">−</span></button></li></ol></div>'
          + '<div class="tk-lift"><header class="tk-lift-head"><span class="tk-phase">Removed</span><b>' + esc(c.beforeLabel || c.label || removed.clusterLabel || "Removed cluster") + '</b><span class="tk-n">' + plural(deckList.length, "step") + "</span></header>"
          + '<ol class="tk-lift-steps">' + deckList.map(x => '<li><button type="button" class="tk-sp' + (x.id === removed.id ? " is-cur" : "") + '" data-removed="' + esc(x.id) + '" data-cluster-entry="' + clusterOfStep(x) + '" data-kind="removed"' + (x.id === removed.id ? ' aria-current="step"' : "") + '><span class="tk-sp-i">' + esc(x.index) + '</span><span class="tk-sp-t">' + esc(x.title || x.fnName) + "</span>" + kindPill("removed") + "</button></li>").join("") + "</ol></div></div>";
      }
      const inFile = steps().map((x, i) => [x, i]).filter(([x]) => x.path === s.path);
      const fns = [...new Map(inFile.map(([x, i]) => [x.fnName || x.title, [x, i]])).values()];
      const node = (sys().tree || []).find(n => n.path === s.path);
      const deck = visitSteps(c, s.clusterKey);
      return '<div class="tk-canvas"><svg class="tk-tether" aria-hidden="true"></svg>'
        + '<div class="tk-filebox"><header><span class="tk-st" data-kind="' + esc(node?.changeKind || s.kind || "unchanged") + '">' + esc(KIND[node?.changeKind || s.kind]?.sym || "·") + '</span><b title="' + esc(s.path) + '">' + esc(baseOf(s.path || "")) + '</b><span class="tk-dir-small">' + esc(dirOf(s.path || "")) + "</span></header>"
        + '<ol class="tk-fns">' + fns.map(([x, i]) => '<li><button type="button" class="tk-fn' + ((x.fnName || x.title) === (s.fnName || s.title) ? " is-cur" : "") + '" data-step="' + i + '" data-fn-slot="' + esc(x.fnName || x.title) + '"><span>' + esc(x.fnName || x.title) + '</span><span class="tk-fn-k">' + (x.kind && x.kind !== "unchanged" ? KIND[x.kind]?.sym || "" : "") + "</span></button></li>").join("") + "</ol></div>"
        + '<div class="tk-lift"><header class="tk-lift-head">' + (c.phase ? '<span class="tk-phase">' + esc(c.phase) + "</span>" : "") + "<b>" + esc(c.afterLabel || c.label || c.beforeLabel || s.clusterLabel || "Cluster") + '</b><span class="tk-dots">' + dots(c.contributors) + '</span><span class="tk-n">' + plural(deck.length, "step") + "</span></header>"
        + '<ol class="tk-lift-steps">' + deck.map(([x, i]) => '<li><button type="button" class="tk-sp' + (i === S.step ? " is-cur" : "") + (agentOk(x.contributors) ? "" : " is-dim") + '" data-step="' + i + '" data-kind="' + esc(x.kind || "unchanged") + '"' + (i === S.step ? ' aria-current="step"' : "") + '><span class="tk-sp-i">' + esc(x.index) + '</span><span class="tk-sp-t">' + esc(x.title || x.fnName) + "</span>" + kindPill(x.kind) + "</button></li>").join("") + "</ol></div></div>";
    }
    function playHtml() {
      const removed = S.view === "removed" ? (sys()?.removedSteps || []).find(x => x.id === S.removedId) || null : null;
      const s = removed || stepOf(S.step), list = steps(), c = s ? clusters()[clusterOfStep(s)] : null;
      const path = clusters().flatMap(x => [...(x.input || []), ...(x.output || [])]).filter((v, i, all) => v && all.indexOf(v) === i);
      const label = removed ? (c?.beforeLabel || c?.label || removed.clusterLabel || "Removed") : (c?.afterLabel || c?.label || c?.beforeLabel || "");
      return '<div class="tk-play-row"><button type="button" class="tk-btn" data-prev aria-label="Previous step"' + (S.step <= 0 ? " disabled" : "") + '>Prev <kbd>j</kbd></button><span class="tk-counter">' + (removed ? "Removed step " + fmt(removed.index) : s ? "Step " + fmt(S.step + 1) + " / " + fmt(list.length) : "Overview") + '</span><button type="button" class="tk-btn" data-next aria-label="Next step"' + (S.step >= list.length - 1 ? " disabled" : "") + ">Next <kbd>k</kbd></button>"
        + (label ? '<span class="tk-play-cl">' + (removed ? '<span class="tk-phase">Removed</span>' : c?.phase ? '<span class="tk-phase">' + esc(c.phase) + "</span>" : "") + esc(label) + "</span>" : "")
        + (c && (c.input?.length || c.output?.length) ? '<span class="tk-io"><span class="tk-mono">' + esc((c.input || []).join(", ") || "—") + '</span> → <span class="tk-mono">' + esc((c.output || []).join(", ") || "—") + "</span></span>" : path.length ? '<span class="tk-io tk-mono">' + esc(path.join(" → ")) + "</span>" : "")
        + "</div>" + (c?.rules?.length ? '<p class="tk-rules">' + c.rules.map(r => "<span>" + esc(r) + "</span>").join("") + "</p>" : "")
        + '<div class="tk-strip" role="group" aria-label="Every step">' + list.map((x, i) => '<button type="button" class="tk-tick' + (i === S.step ? " is-cur" : "") + (i > 0 && list[i - 1].clusterKey !== x.clusterKey ? " is-break" : "") + (agentOk(x.contributors) ? "" : " is-dim") + '" data-step="' + i + '" data-kind="' + esc(x.kind || "unchanged") + '" title="' + esc(x.index + ". " + (x.title || x.fnName || "")) + '" aria-label="Step ' + esc(x.index) + '">' + esc(x.index) + "</button>").join("") + "</div>";
    }
    // The hairline tether: a cubic from the current step on the deck to its function's slot in the file box, and on to the code column.
    // One frame draws it however many scrolls and resizes asked; every layout read comes before the one write.
    let tetherRaf = 0, tetherSvg = null, tetherD = "";
    const queueTether = () => {
      if (!tetherRaf) tetherRaf = requestAnimationFrame(() => ((tetherRaf = 0), tether()));
    };
    function tether() {
      if (!deckable() || S.sub !== "deck") return;
      const svg = el.sys.querySelector(".tk-tether"), canvas = el.sys.querySelector(".tk-canvas");
      if (!svg || !canvas) return;
      const box = canvas.getBoundingClientRect(), height = canvas.scrollHeight;
      const p = canvas.querySelector(".tk-sp.is-cur")?.getBoundingClientRect(), f = canvas.querySelector(".tk-fn.is-cur")?.getBoundingClientRect();
      let d = "";
      if (p) {
        const y0 = p.top - box.top + p.height / 2, x0 = p.left - box.left;
        if (f) {
          const x1 = f.right - box.left, y1 = f.top - box.top + f.height / 2, mid = (x0 + x1) / 2;
          d += '<path class="tk-wire" d="M' + x1 + " " + y1 + "C" + mid + " " + y1 + " " + mid + " " + y0 + " " + x0 + " " + y0 + '"/><circle class="tk-wire-end" cx="' + x1 + '" cy="' + y1 + '" r="2.5"/>';
        }
        if (WIDE.matches && !S.full) {
          const x2 = p.right - box.left, edge = box.width - 1;
          d += '<path class="tk-wire tk-wire-out" d="M' + x2 + " " + y0 + "H" + edge + '"/><circle class="tk-wire-end" cx="' + edge + '" cy="' + y0 + '" r="2.5"/>';
        }
      }
      svg.setAttribute("width", box.width);
      svg.setAttribute("height", height);
      if (svg === tetherSvg && d === tetherD) return;
      tetherSvg = svg;
      tetherD = d;
      svg.innerHTML = d;
    }

    // Structure: directory, file, declared symbols. An index records declarations and what holds them: no call is drawn.
    function structureHtml(s) {
      const mods = (s.modules || []).map(m => ({...m, files: (m.files || []).filter(f => f.touchedBySession || f.symbolDiffs?.length)})).filter(m => m.files.length);
      const rest = (s.modules || []).length - mods.length;
      const sym = x => '<span class="tk-sym" data-sk="' + esc(x.kind || "") + '" title="' + esc((x.container ? x.container + " › " : "") + x.name) + '"><b>' + esc({callable: "ƒ", type: "T", module: "M"}[x.kind] || "·") + "</b>" + esc(x.name) + "</span>";
      const body = mods.map(m => '<section class="tk-mod"><h3 class="tk-mod-h tk-mono">' + esc(m.dir || ".") + '<span class="tk-n">' + plural(m.files.length, "file") + "</span></h3>"
        + m.files.map(f => {
          const diffs = f.symbolDiffs || [], diffKeys = new Set(diffs.map(x => x.key));
          const unchangedSyms = (f.symbols || []).filter(x => !diffKeys.has(x.key));
          return '<article class="tk-modfile' + (agentOk(f.contributors) ? "" : " is-dim") + '"><button type="button" class="tk-modfile-h" data-file="' + esc(f.fileRowId || "") + '"' + (f.fileRowId ? "" : " disabled") + '><b class="tk-mono">' + esc(baseOf(f.path)) + '</b><span class="tk-dots">' + dots(f.contributors) + '</span><span class="tk-fd">' + (f.added || f.removed ? delta(f.added, f.removed) : "") + "</span></button>"
            + (diffs.length ? '<div class="tk-syms">' + diffs.slice(0, S.allSyms.has(f.path) ? diffs.length : SYMBOLS_MAX).map(x => '<span class="tk-symd">' + kindPill(x.changeKind || x.change) + sym(x) + "</span>").join("")
              + (diffs.length > SYMBOLS_MAX && !S.allSyms.has(f.path) ? '<button type="button" class="tk-chip" data-expand-syms="' + esc(f.path) + '">Show all ' + fmt(diffs.length) + "</button>" : "") + "</div>" : "")
            + (unchangedSyms.length ? '<div class="tk-syms">' + unchangedSyms.slice(0, SYMBOLS_MAX).map(sym).join("") + (unchangedSyms.length > SYMBOLS_MAX ? '<span class="tk-quiet">+' + (unchangedSyms.length - SYMBOLS_MAX) + " more</span>" : "") + "</div>" : "") + "</article>";
        }).join("") + "</section>").join("");
      return '<div class="tk-struct">' + (body || '<div class="tk-empty"><b>No touched module</b><span>The index holds no file this session edited.</span></div>') + (rest > 0 ? '<p class="tk-quiet">' + plural(rest, "other module") + " untouched by this session.</p>" : "") + "</div>";
    }

    // System impact from recorded edits alone: where the edits landed, who made them, and where two agents touched one file.
    function impactHtml() {
      const files = (S.changes.files || []).filter(fileOk);
      if (!files.length) return '<div class="tk-empty"><b>' + (S.agent || S.turn != null ? "Nothing matches this filter" : "No file edits recorded yet") + "</b><span>Relay shows what agents edit through file changes. Shell commands are not tracked.</span></div>";
      const dirs = new Map();
      for (const f of files) {
        const d = dirOf(f.displayPath || f.path), row = dirs.get(d) || {dir: d, added: 0, removed: 0, edits: 0, files: [], who: new Set()};
        row.added += f.added || 0;
        row.removed += f.removed || 0;
        row.edits += f.edits || 0;
        row.files.push(f);
        idsOf(f.contributors).forEach(id => row.who.add(id));
        dirs.set(d, row);
      }
      const rows = [...dirs.values()].sort((a, b) => b.added + b.removed - (a.added + a.removed));
      const most = Math.max(1, ...rows.map(r => r.added + r.removed));
      const bar = r => '<svg class="tk-impact-bar" viewBox="0 0 100 6" preserveAspectRatio="none" aria-hidden="true"><rect class="tk-track" width="100" height="6" rx="1"/><rect class="tk-bar-add" width="' + (100 * r.added / most).toFixed(2) + '" height="6"/><rect class="tk-bar-del" x="' + (100 * r.added / most).toFixed(2) + '" width="' + (100 * r.removed / most).toFixed(2) + '" height="6"/></svg>';
      const overlap = files.filter(f => idsOf(f.contributors).length > 1);
      const people = agentOrder().map(c => {
        const mine = files.filter(f => idsOf(f.contributors).includes(String(c.id)));
        if (!mine.length) return "";
        const where = [...new Set(mine.map(f => dirOf(f.displayPath || f.path)))];
        return '<li class="tk-who" data-hue="' + esc(isLead(c) ? "lead" : String(c.hue ?? "none")) + '"><button type="button" class="tk-who-h" data-agent="' + esc(String(c.id)) + '"><i class="tk-dot"></i><b>' + esc(isLead(c) ? "Coordinator" : c.name) + "</b>" + (c.model ? '<span class="tk-quiet">' + esc(c.model) + "</span>" : "") + '<span class="tk-fill"></span><span class="tk-n">' + plural(mine.length, "file") + "</span>" + delta(c.added, c.removed) + "</button>"
          + '<p class="tk-who-dirs tk-mono">' + where.slice(0, 4).map(esc).join("<i>,</i> ") + (where.length > 4 ? " <i>+" + (where.length - 4) + "</i>" : "") + "</p></li>";
      }).join("");
      return '<div class="tk-impact"><section><h3 class="tk-group-h"><span>Where the edits landed</span><span class="tk-n">' + plural(rows.length, "directory", "directories") + '</span></h3><ol class="tk-impact-list">'
        + rows.map(r => '<li><button type="button" class="tk-impact-row" data-file="' + esc(r.files[0].id) + '"><span class="tk-mono tk-impact-dir" title="' + esc(r.dir) + '">' + esc(r.dir) + "</span>" + bar(r) + '<span class="tk-fd">' + delta(r.added, r.removed) + '</span><span class="tk-dots">' + dots([...r.who]) + '</span><span class="tk-n">' + plural(r.files.length, "file") + "</span></button></li>").join("") + "</ol></section>"
        + (people ? '<section><h3 class="tk-group-h"><span>Who changed what</span></h3><ul class="tk-who-list">' + people + "</ul></section>" : "")
        + (overlap.length ? '<section><h3 class="tk-group-h"><span>Edited by more than one agent</span><span class="tk-n">' + plural(overlap.length, "file") + '</span></h3><ul class="tk-files">' + overlap.map(f => '<li><button type="button" class="tk-file" data-file="' + esc(f.id) + '"><span class="tk-st" data-kind="changed">~</span><span class="tk-fname tk-mono">' + esc(f.displayPath || f.path) + '</span><span class="tk-dots">' + dots(f.contributors) + '</span><span class="tk-fd">' + delta(f.added, f.removed) + "</span></button></li>").join("") + "</ul></section>" : "")
        + '<p class="tk-hint">See the system, not only the files: <code>relay tekdek attach &lt;session&gt; &lt;diff.json&gt;</code> or <code>relay tekdek index &lt;session&gt;</code></p></div>';
    }

    // The code column: a step's ledger and diff, or one file's recorded edits in the order they landed.
    function renderCode() {
      if (!S.active || !S.changes) return;
      const full = '<button type="button" class="tk-icon" data-full aria-pressed="' + S.full + '" aria-label="' + (S.full ? "Leave full screen" : "Show the code full screen") + '" title="f">' + (S.full ? "⤡" : "⤢") + "</button>";
      const s = S.view === "step" ? stepOf(S.step) : S.view === "removed" ? (sys()?.removedSteps || []).find(x => x.id === S.removedId) || null : null;
      if (s) {
        const c = clusters()[clusterOfStep(s)];
        const fmtLedger = v => (Array.isArray(v) ? v.filter(Boolean).join("\n") : String(v));
        const ledger = LEDGER.filter(([k]) => Array.isArray(s.ledger?.[k]) ? s.ledger[k].length : s.ledger?.[k]).map(([k, name]) => "<dt>" + name + "</dt><dd>" + esc(fmtLedger(s.ledger[k])) + "</dd>").join("");
        put(el.codeHead, '<span class="tk-badge-step">' + esc(s.index) + '</span><b class="tk-code-title" title="' + esc(s.title || "") + '">' + esc(s.title || s.fnName || "") + "</b>" + full);
        const where = spanText(s.headSpan || s.baseSpan) || s.path || "";
        const lines = s.lines || [];
        put(el.code, '<div class="tk-step-meta">' + kindPill(s.kind, movedText(s) || "") + '<span class="tk-mono tk-where">' + esc(where) + "</span>" + (s.added || s.removed ? delta(s.added, s.removed) : "") + "</div>"
          + (idsOf(s.contributors).length ? '<div class="tk-pills">' + idsOf(s.contributors).map(id => contributorPill(id)).join("") + "</div>" : "")
          + (c ? '<p class="tk-step-cl">' + esc((s.side === "before" ? c.beforeLabel : c.afterLabel) || c.label || "") + (c.phase ? " · " + esc(c.phase) : "") + "</p>" : "")
          + (s.signature ? '<pre class="tk-sig">' + esc(s.signature) + "</pre>" : "")
          + (ledger ? '<dl class="tk-ledger">' + ledger + "</dl>" : "")
          + (s.transition ? '<p class="tk-transition">' + esc(s.transition) + "</p>" : "")
          + (lines.length ? '<div class="tk-diff">' + lines.map(l => '<div class="tk-ln" data-op="' + esc(l.op) + '"><span class="tk-no">' + esc(l.no ?? (l.op === "removed" ? l.oldNo : l.newNo ?? l.oldNo) ?? "") + '</span><span class="tk-mk">' + (l.op === "added" ? "+" : l.op === "removed" ? "−" : "") + '</span><span class="tk-tx">' + (esc(l.text) || " ") + "</span></div>").join("") + "</div>"
            : '<p class="tk-quiet">' + (sys()?.kind === "flow" ? "Reference flow step — inspect recorded session edits below." : s.kind === "unchanged" ? "This step is unchanged in the diff." : "The artifact holds no lines for this step.") + "</p>")
          + (s.fileRowId ? '<button type="button" class="tk-btn tk-to-file" data-file="' + esc(s.fileRowId) + '">Recorded edits to ' + esc(baseOf(s.path || "")) + " →</button>" : ""));
        return;
      }
      const row = S.view === "file" ? fileRow(S.file) : null, code = S.code;
      if (!row && !(code && code.id === S.file && S.view === "file")) {
        put(el.codeHead, '<b class="tk-code-title">Code</b>' + full);
        put(el.code, '<div class="tk-empty"><b>Pick a step or a file</b><span>Its diff shows here, with who made each edit and in which turn.</span></div>');
        return;
      }
      const path = row?.displayPath || code?.displayPath || code?.path || "";
      put(el.codeHead, '<b class="tk-code-title tk-mono" title="' + esc(path) + '">' + esc(baseOf(path)) + '</b><span class="tk-dir-small">' + esc(dirOf(path)) + "</span>" + (row ? '<span class="tk-fd">' + delta(row.added, row.removed) + "</span>" : "") + full);
      if (!code || code.loading) return put(el.code, '<p class="tk-quiet">Reading the edits…</p>');
      if (code.error) return put(el.code, '<div class="tk-empty"><b>Edits unavailable</b><span>' + esc(code.error) + "</span></div>");
      const shown = (code.edits || []).filter(e => agentOk([e.contributorId]) && (S.turn == null || Number(e.turn) === S.turn));
      const hidden = (code.edits || []).length - shown.length;
      put(el.code, (code.status === "patch_unavailable" && !shown.length ? '<div class="tk-empty"><b>Patch unavailable</b><span>T3 recorded the edit but not its lines.</span></div>' : "")
        + shown.map(editHtml).join("")
        + (hidden ? '<p class="tk-quiet">' + plural(hidden, "edit") + " hidden by the filter.</p>" : "")
        + (code.nextCursor != null ? '<button type="button" class="tk-btn tk-more" data-more="' + esc(code.nextCursor) + '">Load more edits (' + fmt((code.totalEdits || 0) - (code.edits || []).length) + " left)</button>" : ""));
    }
    const contributorPill = (id, name) => {
      const who = byId(id), label = name || (isLead(who) ? "Coordinator" : who?.name) || id;
      if (who && !isLead(who) && hooks.jumpAgent) {
        return '<button type="button" class="tk-who-pill is-link" data-jump-agent="' + esc(String(id)) + '" data-hue="' + esc(hueOf(id)) + '" title="Inspect ' + esc(label) + ' on the Depth map"><i class="tk-dot"></i>' + esc(label) + "</button>";
      }
      return '<span class="tk-who-pill" data-hue="' + esc(hueOf(id)) + '"><i class="tk-dot"></i>' + esc(label) + "</span>";
    };
    function editHtml(e) {
      const lines = e.lines || [];
      const head = '<header class="tk-edit-h">' + (e.turn != null ? '<button type="button" class="tk-turn" data-turn="' + esc(e.turn) + '" title="Show turn ' + esc(e.turn) + ' on the Depth map">T' + esc(e.turn) + "</button>" : "")
        + contributorPill(e.contributorId, e.contributorName) + '<span class="tk-edit-kind">' + esc(e.kind || "edit") + "</span>" + (e.status && e.status !== "applied" && e.status !== "completed" ? '<span class="tk-k" data-kind="removed">' + esc(e.status) + "</span>" : "")
        + '<span class="tk-fill"></span>' + (e.added || e.removed ? delta(e.added, e.removed) : "") + (e.at ? '<time class="tk-quiet" datetime="' + esc(e.at) + '">' + esc(new Date(e.at).toLocaleTimeString([], {hour: "2-digit", minute: "2-digit"})) + "</time>" : "") + "</header>";
      const badge = e.patchStatus === "new_only" ? '<p class="tk-badge-line">New file · full write</p>' : e.patchStatus === "raw" ? '<p class="tk-badge-line">Raw patch · not split into hunks</p>' : "";
      const body = e.patchStatus === "patch_unavailable" ? '<p class="tk-quiet tk-unavail">Patch unavailable: T3 recorded this edit without its lines.</p>'
        : lines.length ? '<div class="tk-diff">' + lines.map(l => l.op === "hunk" ? '<div class="tk-ln" data-op="hunk"><span class="tk-tx">' + esc(l.text) + "</span></div>"
          : '<div class="tk-ln" data-op="' + esc(l.op) + '"><span class="tk-no">' + esc(l.oldNo ?? "") + '</span><span class="tk-no">' + esc(l.newNo ?? "") + '</span><span class="tk-mk">' + (l.op === "added" ? "+" : l.op === "removed" ? "−" : "") + '</span><span class="tk-tx">' + (esc(l.text) || " ") + "</span></div>").join("") + "</div>"
          : '<p class="tk-quiet">No lines in this edit.</p>';
      return '<article class="tk-edit" data-hue="' + esc(e.hue != null ? (isLead(byId(e.contributorId)) ? "lead" : String(e.hue)) : hueOf(e.contributorId)) + '">' + head + badge + body + (e.truncated ? '<p class="tk-quiet">Truncated: the rest of this edit is too long to show.</p>' : "") + "</article>";
    }

    // One line that says where the reader is: artifact › cluster › step, or the file and the agent filter. Each part leads back.
    function renderCrumb() {
      const a = artifact(), s = S.view === "step" ? stepOf(S.step) : null, c = s ? clusters()[clusterOfStep(s)] : clusters()[S.cluster];
      const parts = [a ? '<button type="button" data-crumb="artifact">' + esc(a.name) + "</button>" : "<span>Recorded edits</span>"];
      if (deckable() && c) parts.push('<button type="button" data-crumb="cluster">' + esc(c.afterLabel || c.label || c.beforeLabel) + "</button>");
      if (s) parts.push('<button type="button" data-crumb="code">' + esc(s.index + ". " + (s.title || s.fnName || "")) + "</button>");
      else if (S.view === "file" && fileRow(S.file)) parts.push('<button type="button" data-crumb="code" class="tk-mono">' + esc(baseOf(fileRow(S.file).displayPath || fileRow(S.file).path)) + "</button>");
      put(el.crumb, parts.join('<i aria-hidden="true">›</i>') + (S.agent ? '<span class="tk-crumb-agent">· ' + esc(isLead(byId(S.agent)) ? "Coordinator" : byId(S.agent)?.name || S.agent) + "</span>" : ""));
    }

    // ---- Pointer.
    root.addEventListener("click", e => {
      const t = e.target, hit = sel => t.closest(sel);
      let b;
      if ((b = hit("[data-jump-agent]"))) {
        e.stopPropagation();
        hooks.jumpAgent?.(b.dataset.jumpAgent);
        return;
      }
      if ((b = hit("[data-menu]"))) return openMenu(S.menu === b.dataset.menu ? "" : b.dataset.menu);
      if (hit("[data-show-idle]")) {
        S.showIdle = !S.showIdle;
        render();
        return el.agents.querySelector("[data-show-idle]")?.focus();
      }
      if ((b = hit("[data-pick-artifact]"))) {
        closeMenu(true);
        if (b.dataset.pickArtifact === S.artifactId) return;
        S.artifactId = b.dataset.pickArtifact;
        S.view = S.view === "step" ? "" : S.view;
        return loadSystem().then(() => (render(), root.querySelector('[data-menu="artifact"]')?.focus()));
      }
      if ((b = hit("[data-agent]"))) {
        // A menu row picks its agent; a row elsewhere (Who changed what) toggles it.
        const id = b.dataset.agent, inMenu = !!b.closest(".tk-menu-wrap");
        if (inMenu) S.menu = "";
        setAgent(inMenu ? id : S.agent === id ? "" : id);
        if (inMenu) el.agents.querySelector("[data-menu]")?.focus();
        return;
      }
      if ((b = hit("[data-expand-syms]"))) {
        S.allSyms.add(b.dataset.expandSyms);
        return renderSystem();
      }
      if (hit("[data-clear-turn]")) {
        S.turn = null;
        return render();
      }
      if (hit("[data-failed]")) {
        S.failedOpen = !S.failedOpen;
        return render();
      }
      if ((b = hit("[data-pane]"))) {
        S.pane = b.dataset.pane;
        if (S.pane === "code" && !S.view) {
          if (deckable() && steps().length) {
            const c = clusters()[S.cluster];
            const entry = c ? steps().findIndex(x => x.index === c.entryStep) : 0;
            S.step = entry >= 0 ? entry : 0;
            S.view = "step";
          } else {
            const first = visibleFiles()[0];
            if (first) return goFile(first.id, true);
          }
        }
        return render();
      }
      if (hit("[data-files]")) {
        S.files = !S.files;
        return render();
      }
      if (hit("[data-tree-fold]")) {
        S.treeShut = !S.treeShut;
        root.toggleAttribute("data-tk-tree-shut", S.treeShut);
        return queueTether(); // the columns moved; the deck's wire follows its step
      }
      if (hit("[data-full]")) return toggleFull();
      if ((b = hit("[data-sub]"))) {
        S.sub = b.dataset.sub;
        if (S.sub === "deck" && S.step < 0) return enterCluster(S.cluster);
        return render();
      }
      if ((b = hit("[data-dir]"))) {
        S.shutDirs[S.shutDirs.has(b.dataset.dir) ? "delete" : "add"](b.dataset.dir);
        return renderTree();
      }
      if ((b = hit("[data-turn]"))) {
        e.stopPropagation(); // the page would read this click as one beside the card it is about to open, and close it
        return hooks.jumpTurn(Number(b.dataset.turn));
      }
      if ((b = hit("[data-more]"))) return loadCode(S.file, Number(b.dataset.more));
      if ((b = hit("[data-toggle]"))) {
        S.cluster = Number(b.dataset.toggle);
        S.open = S.open === S.cluster ? -1 : S.cluster;
        return render();
      }
      if ((b = hit("[data-step]"))) return goStep(Number(b.dataset.step));
      if ((b = hit("[data-cluster-entry]"))) {
        const ci = Number(b.dataset.clusterEntry);
        enterCluster(ci);
        Object.assign(S, {view: "removed", removedId: b.dataset.removed, cluster: ci});
        return render();
      }
      if ((b = hit("[data-cluster]"))) return enterCluster(Number(b.dataset.cluster));
      if (hit("[data-prev]")) return goStep(S.step - 1);
      if (hit("[data-next]")) return goStep(S.step + 1);
      if ((b = hit("[data-crumb]"))) {
        const to = b.dataset.crumb;
        if (to === "artifact") Object.assign(S, {sub: sys()?.kind === "diff" ? "overview" : S.sub, open: -1, pane: "system"});
        else if (to === "cluster") Object.assign(S, {sub: sys()?.kind === "diff" ? "overview" : "deck", open: S.cluster, pane: "system"});
        else S.pane = "code";
        return render();
      }
      if ((b = hit("[data-file]")) && b.dataset.file) {
        // A flow file with steps opens on the deck at its first step; any other file opens its recorded edits.
        const node = (sys()?.tree || []).find(n => n.path === b.dataset.path);
        const first = deckable() && node?.stepIndices?.length ? steps().findIndex(s => node.stepIndices.includes(s.index)) : -1;
        if (first >= 0 && !b.closest(".tk-code")) {
          S.files = false;
          return goStep(first);
        }
        return goFile(b.dataset.file, !WIDE.matches);
      }
      if ((b = hit("[data-path]")) && !b.dataset.file) {
        const node = (sys()?.tree || []).find(n => n.path === b.dataset.path);
        const first = node?.stepIndices?.length ? steps().findIndex(s => node.stepIndices.includes(s.index)) : -1;
        if (first >= 0) goStep(first);
      }
    });
    el.sys.addEventListener("scroll", queueTether, {passive: true});
    // A click anywhere outside an open menu closes it.
    document.addEventListener("click", e => {
      if (S.menu && !e.target.closest?.(".tk-menu-wrap")) closeMenu(false);
    });

    // Opening a menu puts focus on its checked item; closing it can give focus back to its trigger.
    function openMenu(name) {
      const was = S.menu;
      S.menu = name;
      render();
      if (name) (root.querySelector('.tk-pop [aria-checked="true"]') || root.querySelector(".tk-pop [role^=menuitem]"))?.focus();
      else if (was) root.querySelector('[data-menu="' + was + '"]')?.focus();
    }
    function closeMenu(refocus) {
      const was = S.menu;
      if (!was) return;
      S.menu = "";
      render();
      if (refocus) root.querySelector('[data-menu="' + was + '"]')?.focus();
    }

    function toggleFull() {
      S.full = !S.full;
      if (S.full) S.pane = "code";
      render();
    }

    // ---- Keys. ⌘ and Ctrl combinations belong to the page: ⌘1–9, ⌘K, ⌘↵ and ⌥N keep working. A focused button or field keeps
    // its own Enter and Space. Escape steps back one thing at a time and leaves Changes last.
    function key(e) {
      if (!S.active || e.metaKey || e.ctrlKey || e.altKey || e.isComposing) return false;
      const k = e.key, typing = e.target.closest?.("input,textarea,select,[contenteditable]");
      if (typing && k !== "Escape") return false;
      if ((k === "Enter" || k === " ") && e.target.closest?.("button,a,select")) return false;
      const focused = e.target.closest?.("[data-cluster]");
      if (focused && (k === "Enter" || k === " ")) S.cluster = Number(focused.dataset.cluster);
      const deck = deckable() && S.sub === "deck", over = deckable() && S.sub === "overview";
      const inCode = el.code.contains(document.activeElement) && S.view === "file";
      const done = () => (e.preventDefault(), true);
      // An open menu has the arrows and Escape. Its items are buttons: Enter and Space press them.
      if (S.menu && k === "Escape") return closeMenu(true), done();
      if (S.menu && (k === "ArrowDown" || k === "ArrowUp")) {
        const items = [...root.querySelectorAll(".tk-pop [role^=menuitem]")], at = items.indexOf(document.activeElement);
        items[(at + (k === "ArrowDown" ? 1 : at < 0 ? 0 : -1) + items.length) % items.length]?.focus();
        return done();
      }
      if (k === "Escape") {
        if (S.full) return toggleFull(), done();
        if (S.files) return (S.files = false), render(), done();
        if (!WIDE.matches && S.pane === "code" && S.view) return (S.pane = "system"), render(), done();
        if (over && S.open >= 0) return (S.open = -1), render(), done();
        if (deck && sys().kind === "diff") return (S.sub = "overview"), (S.view = S.view === "step" ? "" : S.view), render(), done();
        if (S.turn != null) return (S.turn = null), render(), done();
        if (S.agent) return setAgent(""), done();
        return hooks.exit(), done();
      }
      if (!S.changes) return false;
      // Tekdek's keys: k or → is the next step, j or ← the one before, h and l the cluster. ↓ and ↑ walk the clusters of
      // Before | After, the steps of the deck, the edits of a file's code, and the files when there are no steps.
      const next = k === "k" || k === "ArrowRight", prev = k === "j" || k === "ArrowLeft", down = k === "ArrowDown", up = k === "ArrowUp";
      if (next || prev || down || up) {
        const by = next || down ? 1 : -1, sideways = k === "ArrowLeft" || k === "ArrowRight";
        if (inCode) return sideways ? false : (moveEdit(by), done()); // ← and → scroll a long diff line
        if (deck) return goStep(Math.max(0, Math.min(steps().length - 1, S.step + by))), done();
        if (over) {
          if (down || up) return moveCluster(by), done();
          enterCluster(S.cluster); // the first step press enters the selected cluster; the next ones walk its steps
          if (by < 0 && S.view === "step" && S.step > 0) goStep(S.step - 1);
          return done();
        }
        if (sideways) return false;
        return moveFile(by), done();
      }
      if (k === "h" || k === "l") {
        if (!deckable()) return false;
        return moveCluster(k === "l" ? 1 : -1), done();
      }
      if (k === " " && over) {
        S.open = S.open === S.cluster ? -1 : S.cluster;
        return render(), done();
      }
      if (k === "Enter") {
        if (over) return enterCluster(S.cluster), done();
        if (deck || S.file) return (S.pane = "code"), render(), el.code.focus({preventScroll: true}), done();
        const first = visibleFiles()[0];
        if (first) return goFile(first.id, true), done();
        return false;
      }
      if (k === "f") return toggleFull(), done();
      if (k === "a") return cycleAgent(), done();
      return false;
    }

    return {
      // Shows the workspace for a session. `want` filters it: {id, threadId, t3Url} for an agent, {lead: true}, or {turn}.
      open(session, want) {
        const other = session !== S.session;
        if (other) Object.assign(S, {session, changes: null, error: "", artifactId: "", system: null, systemFor: "", systemKey: "", agent: "", turn: null, open: -1, step: -1, file: "", view: "", code: null, codeFor: "", full: false, pane: "system", files: false, failedOpen: false, menu: "", showIdle: false, allSyms: new Set()});
        S.active = true;
        root.hidden = false;
        if (want) {
          S.agent = "";
          S.turn = null;
          S.want = want;
          resolveWant();
        }
        render();
        loadChanges(true);
        root.focus({preventScroll: true});
      },
      close() {
        S.active = false;
        root.hidden = true;
      },
      // Each refresh of the page. Open, the workspace reads its changes again; closed, only the badge's count, and seldom.
      sync(session) {
        if (session !== S.session) {
          S.session = session;
          S.changes = null;
          S.readAt = 0;
          if (!S.active) return loadChanges(false);
        }
        if (S.active || Date.now() - S.readAt > SYNC_MS) loadChanges(false);
      },
      key,
      get active() {
        return S.active;
      },
      get session() {
        return S.session;
      },
    };
  }

  const extension = {
    id: "tekdek",
    name: "tekdek",
    title: "Changes",
    view: "changes",
    cardAction: "View changes",
    agentAction: "Changes",
    paletteAction: "View changes",
    mount,
    KINDS,
    LEDGER,
  };
  if (typeof module === "object") module.exports = {TEKDEK: extension};
  else (globalThis.RELAY_EXTENSIONS ||= []).push(extension);
})();
