import init, { Simulator } from "./pkg/simulator.js";

const EXAMPLES = {
  "Spend, then dispute": [
    ["deposit", "1", "1", "100"],
    ["deposit", "2", "2", "60.5"],
    ["withdrawal", "1", "3", "80"],
    ["withdrawal", "2", "4", "75"],
    ["dispute", "1", "1", ""],
    ["chargeback", "1", "1", ""],
    ["deposit", "1", "5", "20"],
  ],
  "Dispute twice": [
    ["deposit", "1", "1", "40"],
    ["deposit", "1", "2", "25"],
    ["dispute", "1", "1", ""],
    ["dispute", "1", "1", ""],
    ["resolve", "1", "1", ""],
    ["dispute", "1", "1", ""],
  ],
  "Partner mistakes": [
    ["deposit", "1", "1", "50"],
    ["dispute", "2", "1", ""],
    ["resolve", "1", "1", ""],
    ["dispute", "1", "9", ""],
    ["deposit", "1", "1", "10"],
    ["deposit", "1", "2", "0.00001"],
  ],
};

const APPLIED = {
  deposit: "Applied. Available funds went up.",
  withdrawal: "Applied. Available funds went down.",
  dispute: "Applied. The deposit moved from available to held. The total did not change.",
  resolve: "Applied. The deposit moved back from held to available.",
  chargeback: "Applied. The held deposit left the account, and the account is now locked.",
};

const $ = (id) => document.getElementById(id);

let rows = [];
let results = [];
let simulator;

function load(name) {
  rows = [...EXAMPLES[name]];
  for (const button of $("scenarios").children) {
    button.ariaPressed = button.textContent === name;
  }
  restart();
}

function restart() {
  simulator = new Simulator();
  results = [];
  render();
}

function step() {
  results.push(simulator.apply(...rows[results.length]));
}

function element(tag, className, ...children) {
  const node = document.createElement(tag);
  node.className = className;
  node.append(...children);
  return node;
}

function renderRow(row, index) {
  const result = results[index];
  const [kind, client, tx, amount] = row;
  const outcome = result === undefined ? "" : result.split(":")[0] || "applied";
  const state = result === undefined ? "waiting" : index === results.length - 1 ? "latest" : "";
  return element("tr", state,
    element("td", "", kind),
    element("td", "number", client),
    element("td", "number", tx),
    element("td", "number", amount),
    element("td", result ? "rejected" : "applied", outcome),
  );
}

function bar(className, from, to, scale) {
  const node = element("i", className);
  node.style.left = `${scale(Math.min(from, to))}%`;
  if (className !== "zero") {
    node.style.width = `${scale(Math.max(from, to)) - scale(Math.min(from, to))}%`;
  }
  return node;
}

function renderAccount([client, available, held, total, locked], scale) {
  // Numbers only size the bars. The figures are the engine's own text.
  const free = Number(available);
  const track = element("div", "track",
    bar(free < 0 ? "owed" : "available", 0, free, scale),
    bar("held", Math.max(free, 0), Math.max(free, 0) + Number(held), scale),
    bar("zero", 0, 0, scale),
  );
  const figures = element("dl", "");
  for (const [name, value] of Object.entries({ Available: available, Held: held, Total: total })) {
    figures.append(element("div", "", element("dt", "", name), element("dd", "", value)));
  }
  const head = element("div", "account-head", `Client ${client}`);
  if (locked === "true") {
    head.append(element("span", "lock", "Locked"));
  }
  return element("article", "", head, track, figures);
}

function render() {
  $("rows").replaceChildren(...rows.map(renderRow));
  $("step").disabled = $("run").disabled = results.length === rows.length;
  $("reset").disabled = results.length === 0;

  const latest = results.at(-1);
  $("message").className = latest ? "rejected" : "";
  $("message").textContent = latest === undefined
    ? "Nothing yet. Press Step to send the first transaction."
    : latest ? `Skipped, ${latest}. No balance changed.` : APPLIED[rows[results.length - 1][0]];

  const accounts = simulator.accounts().trim().split("\n").slice(1).map((line) => line.split(","));
  const low = Math.min(0, ...accounts.map((account) => Number(account[1])));
  const high = Math.max(1, ...accounts.map((account) => Math.max(Number(account[1]), 0) + Number(account[2])));
  const scale = (value) => ((value - low) / (high - low)) * 100;
  $("accounts").replaceChildren(...accounts.map((account) => renderAccount(account, scale)));
}

// Until the engine is ready, the page keeps its loading message and ignores the form.
await init();

$("step").onclick = () => {
  step();
  render();
};
$("run").onclick = () => {
  while (results.length < rows.length) step();
  render();
};
$("reset").onclick = restart;
$("add").onsubmit = (event) => {
  event.preventDefault();
  rows.push([...new FormData(event.target).values()].map((value) => value.trim()));
  event.target.reset();
  render();
};

for (const name of Object.keys(EXAMPLES)) {
  const button = element("button", "", name);
  button.onclick = () => load(name);
  $("scenarios").append(button);
}
load(Object.keys(EXAMPLES)[0]);
