import { test } from "node:test";
import assert from "node:assert/strict";
import type { Snapshot } from "./api";
import { EnvironmentView } from "./workspace";
import { SelectionControls } from "./selection";
import { stateTone } from "./ui";

const env = {
  node: "host-a",
  environment: "main",
  project: "llama",
  service: "svc",
  container: "running",
  server: "ready",
  busy: false,
  version: "default",
  model: "default.gguf",
  versions: ["default", "context-64k"],
  models: [
    { id: "m", path: "default.gguf", files: ["default.gguf"], size: 1 },
    { id: "active-m", path: "active.gguf", files: ["active.gguf"], size: 1 },
  ],
  active: { model: "active-m", version: "context-64k" },
  requested: null,
  operation: null,
  runner: null,
  error: null,
  inventory_error: null,
} as Snapshot;
const treeNodes = (value: any): any[] =>
  Array.isArray(value)
    ? value.flatMap(treeNodes)
    : value && typeof value === "object"
      ? [value, ...treeNodes(value.props?.children)]
      : [];
const text = (value: any): string =>
  Array.isArray(value)
    ? value.map(text).join("")
    : value && typeof value === "object"
      ? text(value.props?.children)
      : value == null
        ? ""
        : String(value);
const render = (snapshot: Snapshot, extra: Record<string, unknown> = {}) =>
  EnvironmentView({
    nodeId: "node-a",
    snapshot,
    cached: false,
    onDraftChange() {},
    async act() {},
    ...extra,
  });

test("current model and launch drafts are separate; initial form follows confirmed active selection", () => {
  const view = render(env);
  const controls = treeNodes(view).find(
    (node) => node.type === SelectionControls,
  );
  assert.equal(controls.props.version, "context-64k");
  assert.equal(controls.props.model, "active-m");
  assert.match(text(view), /active.gguf/);
  assert.match(text(view), /Current selection/);
  assert.match(text(view), /Restart inference/);
  const drafted = render(env, { draft: { model: "m", version: "default" } });
  assert.match(text(drafted), /Not applied/);
  assert.match(text(drafted), /Switch model/);
  assert.equal(
    treeNodes(drafted).find((node) => node.props?.class === "active-model")
      .props.children,
    "active.gguf",
  );
});
test("disabled command state has a precise reason, not a fictional busy operation", () => {
  const view = render(env, {
    blockedReason: "Status is unverified. Commands resume after a fresh read.",
    cached: true,
  });
  const buttons = treeNodes(view).filter((node) => node.type === "button");
  assert.equal(buttons.length, 2);
  assert.ok(buttons.every((node) => node.props.disabled));
  assert.ok(buttons.every((node) => node.props.title.includes("unverified")));
  assert.match(text(view), /Status is unverified/);
  assert.doesNotMatch(text(view), / · busy/);
  assert.equal(
    treeNodes(view).find((node) => node.type === SelectionControls).props.busy,
    true,
  );
});
test("stopped and unknown state never present an active model; safe Start remains distinct", () => {
  const stopped = render({ ...env, server: "stopped" });
  assert.match(text(stopped), /No model loaded/);
  assert.match(text(stopped), /Start inference/);
  assert.doesNotMatch(text(stopped), /active.gguf/);
  const unknown = render({ ...env, server: "unknown" });
  assert.match(text(unknown), /No active model confirmed/);
  assert.match(text(unknown), /Start \/ switch inference — state unknown/);
  assert.equal(
    treeNodes(unknown).find((node) => node.type === "button").props.disabled,
    false,
  );
});
test("node reachability, container running, and inference readiness are independent states", () => {
  assert.equal(stateTone("online"), "positive");
  assert.equal(stateTone("stopped"), "neutral");
  assert.equal(stateTone("unknown"), "warning");
  assert.equal(stateTone("ready", true), "warning");
  assert.equal(stateTone("offline"), "danger");
});
