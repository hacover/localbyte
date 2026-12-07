import { test } from "node:test";
import assert from "node:assert/strict";
import { ConsoleHeader } from "./console";
import type { DashboardState } from "./freshness";

const now = 1_800_000_000_000;
const flatten = (node: any): string =>
  Array.isArray(node)
    ? node.map(flatten).join("")
    : node && typeof node === "object"
      ? flatten(node.props?.children)
      : node == null
        ? ""
        : String(node);
const state: DashboardState = {
  inventoryHealth: { succeededAt: now - 3000 },
  snapshots: {},
  snapshotHealth: {},
};

test("disconnected SSE does not falsely invalidate independently verified status", () => {
  const text = flatten(ConsoleHeader({ connected: false, state, now }));
  assert.match(text, /SSE disconnected/);
  assert.match(text, /Verified 3s ago/);
  assert.doesNotMatch(text, /STALE/);
});
test("connected SSE never extends authoritative verification or hides read failure", () => {
  const expired = flatten(
    ConsoleHeader({ connected: true, state, now: now + 30_000 }),
  );
  assert.match(expired, /SSE connected/);
  assert.match(expired, /STALE · last verified 33s ago/);
  const failed = flatten(
    ConsoleHeader({
      connected: true,
      state: {
        ...state,
        inventoryHealth: {
          ...state.inventoryHealth,
          error: "network read failed",
        },
      },
      now,
    }),
  );
  assert.match(failed, /STALE · last verified 3s ago/);
});
test("initial header never invents a verification timestamp", () => {
  const text = flatten(
    ConsoleHeader({
      connected: true,
      state: { ...state, inventoryHealth: {} },
      now,
    }),
  );
  assert.match(text, /Awaiting verification/);
  assert.doesNotMatch(text, /Verified 0s|NaN|undefined/);
});
