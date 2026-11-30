// Shared pieces for the concept screens: an inline icon set (Lucide-style
// paths, so nothing loads from the network) and the left rail.
const ICONS = {
  home: "M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z",
  folder: "M4 20h16a1 1 0 0 0 1-1V8a1 1 0 0 0-1-1h-8l-2-3H4a1 1 0 0 0-1 1v14a1 1 0 0 0 1 1z",
  activity: "M22 12h-4l-3 9L9 3l-3 9H2",
  graph: "M18 8a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM6 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM18 22a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM8.6 13.5l6.8 4M15.4 6.5l-6.8 4",
  memory: "M12 8c4.4 0 8-1.3 8-3s-3.6-3-8-3-8 1.3-8 3 3.6 3 8 3zM4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3",
  search: "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16zM21 21l-4.3-4.3",
  inbox: "M22 12h-6l-2 3h-4l-2-3H2M5.5 5h13L22 12v7a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1v-7z",
  check: "M20 6 9 17l-5-5",
  x: "M18 6 6 18M6 6l12 12",
  branch: "M6 3v12M18 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM18 9a9 9 0 0 1-9 9",
  file: "M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8zM14 2v6h6",
  edit: "M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z",
  eye: "M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z",
  zap: "M13 2 3 14h9l-1 8 10-12h-9z",
  up: "M12 19V5M5 12l7-7 7 7",
  sparkles: "M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9zM19 16l.8 2.2L22 19l-2.2.8L19 22l-.8-2.2L16 19l2.2-.8z",
  clock: "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM12 6v6l4 2",
  commit: "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM3 12h6M15 12h6",
  terminal: "M4 17l6-6-6-6M12 19h8",
  right: "M9 18l6-6-6-6",
  down: "M6 9l6 6 6-6",
  sliders: "M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6",
  plus: "M12 5v14M5 12h14",
  pause: "M6 4h4v16H6zM14 4h4v16h-4z",
  alert: "M12 9v4M12 17h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z",
  push: "M12 3v12M7 8l5-5 5 5M5 21h14",
  dollar: "M12 1v22M17 5H9.5a3.5 3.5 0 0 0 0 7h5a3.5 3.5 0 0 1 0 7H6",
  message: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z",
  users: "M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM22 21v-2a4 4 0 0 0-3-3.9M16 3.1a4 4 0 0 1 0 7.8",
  shield: "M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z",
  external: "M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6",
  undo: "M3 7v6h6M21 17a9 9 0 0 0-15-6.7L3 13",
  book: "M4 19.5A2.5 2.5 0 0 1 6.5 17H20V2H6.5A2.5 2.5 0 0 0 4 4.5zM4 19.5V22h16v-5",
  play: "M6 4l14 8-14 8z",
  globe: "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM2 12h20M12 2a15 15 0 0 1 0 20M12 2a15 15 0 0 0 0 20",
};

function icon(name, size) {
  const s = size ? ` style="width:${size}px;height:${size}px"` : "";
  return `<svg class="i" viewBox="0 0 24 24"${s}><path d="${ICONS[name] || ""}"/></svg>`;
}

const PROJECTS = [
  ["projects", "#7aa2ff", "warn"], ["agent-log-db", "#4cc38a", ""], ["mitd", "#e5a54b", "warn"],
  ["galleries", "#b08cff", ""], ["hl-frontend", "#f0707a", ""], ["portfolio", "#5ad1d1", ""],
  ["vod-clipper", "#e58fd3", "warn"], ["openrouter-character-video", "#9fd36a", ""], ["clawd", "#d6b36a", ""],
];

function rail(active, project) {
  const nav = [
    ["home", "home", "Home", '<span class="count need">2</span>'],
    ["runs", "activity", "Runs", '<span class="count live">3 live</span>'],
    ["graph", "graph", "Activity", ""],
    ["memory", "memory", "Memory", ""],
  ];
  return `
  <div class="brand"><div class="logo">D</div><b>DevDeck</b></div>
  <div class="search">${icon("search", 14)}<span>Search or run…</span><kbd>⌘K</kbd></div>
  <nav class="nav">${nav.map(([id, ic, label, extra]) => `<a class="${id === active ? "on" : ""}">${icon(ic)}${label}${extra}</a>`).join("")}</nav>
  <div class="label">Projects</div>
  <div class="projects">${PROJECTS.map(([n, c, st]) => `
    <div class="proj ${n === project ? "on" : ""}"><span class="av" style="background:${c}">${n[0].toUpperCase()}</span><span class="ell">${n}</span>${st ? `<span class="st" style="background:var(--${st})"></span>` : ""}</div>`).join("")}
    <div class="proj faint">${icon("plus", 14)} Add a folder</div>
  </div>
  <div class="foot"><span>Spent today <b style="color:var(--fg)">$0.78</b></span>${icon("sliders")}</div>`;
}

document.querySelectorAll("[data-rail]").forEach((el) => {
  el.classList.add("rail");
  el.innerHTML = rail(el.dataset.rail, el.dataset.project);
});
document.querySelectorAll("[data-i]").forEach((el) => {
  el.outerHTML = icon(el.dataset.i, el.dataset.s);
});

// Project header with its tabs, for the per-project screens.
function projectTop(tab) {
  const tabs = [["overview", "Overview", ""], ["changes", "Changes", "23"], ["history", "History", ""], ["prs", "Pull requests", ""], ["scripts", "Scripts", ""], ["map", "Code map", ""], ["agents", "Agents", "2"]];
  return `
  <div class="ptop">
    <div class="row" style="gap:14px">
      <span class="av" style="width:34px;height:34px;border-radius:10px;background:#7aa2ff;display:grid;place-items:center;font:600 15px var(--sans);color:#0d0f12">P</span>
      <div><div class="row" style="gap:10px"><h1>projects</h1><span class="chip">${icon("branch", 12)}devdeck-rs-release</span><span class="chip">Next.js</span></div>
      <div class="crumb mono">~/dev/projects</div></div>
      <div class="actions" style="margin-left:auto;display:flex;gap:8px;align-items:center">
        <span class="server"><span class="dot" style="color:var(--faint)"></span>Dev server stopped <span class="mono faint">:4321</span></span>
        <span class="btn primary">${icon("play", 14)}Start</span>
        <span class="btn">${icon("external", 14)}Open in editor</span>
      </div>
    </div>
    <div class="tabs">${tabs.map(([id, l, n]) => `<span class="${id === tab ? "on" : ""}">${l}${n ? `<em>${n}</em>` : ""}</span>`).join("")}</div>
  </div>`;
}
document.querySelectorAll("[data-ptop]").forEach((el) => { el.outerHTML = projectTop(el.dataset.ptop); });
document.querySelectorAll("[data-i]").forEach((el) => { el.outerHTML = icon(el.dataset.i, el.dataset.s); });
