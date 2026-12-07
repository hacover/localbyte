// Console design + state regression. Isolated, timestamped fixtures only.
// Every non-GET/HEAD request is blocked both in Chromium and by the loopback server.
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || "playwright");
const http = require("http"),
  fs = require("fs"),
  path = require("path"),
  assert = require("assert/strict");
const out =
  process.env.CONSOLE_EVIDENCE_DIR || "/tmp/localbyte-console-redesign";
fs.mkdirSync(out, { recursive: true });
let clock = Date.now(),
  step = 0,
  count = 3,
  scenario = "normal",
  failInventory = false,
  sseDisconnected = false,
  networkMutations = 0,
  intercepted = 0;
const streams = new Set();
const ids = () => Array.from({ length: count }, (_, index) => String(index));
const name = (id) =>
  id === "0"
    ? "tuf-env"
    : id === "1"
      ? "rog-env"
      : id === "2"
        ? "ms7996-env"
        : `gpu-worker-${id}-${"long-workstation-name-".repeat(3)}`;
const summary = (id) => ({
  node_id: id,
  name: name(id),
  api_version: "1.1",
  is_local: id === "0",
  status: scenario === "offline" && id === "2" ? "offline" : "online",
  stale: scenario === "offline" && id === "2",
  last_seen: clock / 1000,
  endpoint: id === "0" ? null : `http://192.0.2.${Number(id) + 10}:9140`,
  error: null,
});
function snapshot(id) {
  const state = id === "1" ? "stopped" : id === "2" ? "unknown" : "ready";
  const active =
    state === "ready" ? { model: "spark", version: "context-64k" } : null;
  const models = [
    {
      id: "spark",
      path: "Spark-X2.6-4B-Q4_K_M.gguf",
      files: ["spark.gguf"],
      size: 2e9,
    },
    {
      id: "long",
      path: "models/" + "Long-model-name-".repeat(12) + ".gguf",
      files: ["long.gguf"],
      size: 3e9,
    },
  ];
  const env = {
    node: name(id),
    environment: "llama-main",
    project: "llama",
    service: "llama-svc",
    versions: ["installed", "context-64k"],
    version: "installed",
    model: models[0].path,
    requested: null,
    active,
    models,
    container: "running",
    server: state,
    busy: false,
    error: null,
    inventory_error: null,
    operation: null,
    runner: active
      ? {
          pid: 42,
          generation: 1,
          diagnostics: "fixture diagnostics",
          launch: { ...active, args: ["--ctx-size", "65536"] },
        }
      : null,
  };
  const util =
    scenario === "unavailable"
      ? 0
      : [12, 18, 30, 65, 38, 17, 26, 48, 31, 16][step % 10];
  return {
    ...summary(id),
    snapshot: {
      node: name(id),
      node_id: id,
      boot_id: `boot-${id}`,
      observed_at: clock / 1000,
      projects: [
        {
          id: "llama",
          project_name: "llama-cpp",
          compose_file: "/fixture/compose.yaml",
          services: ["llama-svc"],
          busy: false,
          operation: null,
        },
      ],
      environments: [env],
      metrics: {
        status: "available",
        sampled_at: clock / 1000,
        cpu: { status: "available", usage_percent: util, logical_cores: 16 },
        memory: {
          status: "available",
          used_bytes: (7 + step / 20) * 1024 ** 3,
          total_bytes: 32 * 1024 ** 3,
        },
        gpus:
          scenario === "unavailable"
            ? {
                status: "unsupported",
                error: "NVML not available on this node",
                devices: [],
              }
            : {
                status: "available",
                devices: [0, 1].map((index) => ({
                  index,
                  uuid: `${id}-GPU-${index}`,
                  name: index ? "NVIDIA RTX 3090" : "NVIDIA GeForce RTX 4090",
                  status: "available",
                  utilization_percent: index ? 0 : util,
                  vram_used_bytes: (index ? 6 : 12 + step / 20) * 1024 ** 3,
                  vram_total_bytes: 24 * 1024 ** 3,
                  error: null,
                })),
              },
      },
    },
  };
}
const server = http.createServer((req, res) => {
  if (!["GET", "HEAD"].includes(req.method)) {
    networkMutations++;
    res.writeHead(405);
    res.end();
    return;
  }
  if (req.url === "/api/v1/events") {
    if (sseDisconnected) {
      res.writeHead(503);
      res.end();
      return;
    }
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    res.write(": connected\n\n");
    streams.add(res);
    res.on("close", () => streams.delete(res));
    return;
  }
  if (req.url.startsWith("/api/")) {
    res.setHeader("Content-Type", "application/json");
    if (req.url === "/api/v1/nodes") {
      if (failInventory) {
        res.writeHead(503);
        res.end(JSON.stringify({ error: "fixture inventory unavailable" }));
        return;
      }
      res.end(
        JSON.stringify({
          local_node_id: "0",
          boot_id: "fleet",
          revision: step,
          nodes: ids().map(summary),
        }),
      );
      return;
    }
    if (req.url === "/api/v1/distribution") {
      res.end(
        JSON.stringify({
          available: false,
          compatibility: "Linux x86_64/glibc",
          reason: "Fixture has no release sidecar",
        }),
      );
      return;
    }
    res.end(JSON.stringify(snapshot(req.url.split("/")[4])));
    return;
  }
  const file = {
    "/": "index.html",
    "/app.js": "app.js",
    "/style.css": "style.css",
  }[req.url];
  if (!file) {
    res.writeHead(404);
    res.end();
    return;
  }
  res.setHeader(
    "Content-Type",
    file.endsWith(".js")
      ? "text/javascript"
      : file.endsWith(".css")
        ? "text/css"
        : "text/html",
  );
  res.end(fs.readFileSync(path.join(__dirname, "../dist", file)));
});
(async () => {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.CHROMIUM_EXECUTABLE_PATH || undefined,
  });
  const screenshots = [],
    consoleErrors = [],
    errors = [],
    geometries = [],
    contrast = [];
  try {
    const context = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      colorScheme: "dark",
      reducedMotion: "reduce",
    });
    const page = await context.newPage();
    page.on("pageerror", (error) => errors.push(String(error)));
    page.on("console", (message) => {
      if (message.type() === "error") consoleErrors.push(message.text());
    });
    await page.addInitScript((time) => {
      window.__clock = time;
      Date.now = () => window.__clock;
    }, clock);
    await page.route("**/*", (route) => {
      if (["GET", "HEAD"].includes(route.request().method()))
        return route.continue();
      intercepted++;
      return route.abort();
    });
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    await page
      .locator(".running-now strong")
      .filter({ hasText: "ready" })
      .waitFor();
    const noOverflow = async () =>
      assert.equal(
        await page.evaluate(
          () => document.documentElement.scrollWidth <= innerWidth,
        ),
        true,
        "No document horizontal overflow",
      );
    const select = (id) =>
      page.locator(`.node-chip[data-node-id="${id}"]`).click();
    const refresh = async () => {
      await page.evaluate((time) => {
        window.__clock = time;
      }, clock);
      const response = page.waitForResponse((response) =>
        response.url().endsWith(`/nodes/${awaitedId}/snapshot`),
      );
      for (const stream of streams)
        stream.write("event: metrics_changed\ndata: {}\n\n");
      await response;
      await page.waitForTimeout(35);
    };
    let awaitedId = "0";
    const shot = async (name) => {
      await page.evaluate(() => scrollTo(0, 0));
      await noOverflow();
      const file = path.join(out, `${name}.png`);
      await page.screenshot({ path: file, fullPage: true });
      screenshots.push(file);
    };
    // Real fixture timestamp increments—not injected chart histories.
    for (step = 1; step <= 20; step++) {
      clock += 2000;
      await refresh();
    }
    assert.match(
      await page
        .locator(".resource-chart svg")
        .first()
        .getAttribute("aria-label"),
      /21 observed samples/,
    );
    assert.equal(
      await page.locator(".metric-value").first().innerText(),
      "12.0%",
    );
    assert.equal(await page.locator(".gpu-item").count(), 2);
    assert.equal(await page.locator(".resource-chart svg").count(), 6);
    assert.equal(
      await page.locator(".inference-stack .primary-button").innerText(),
      "Restart inference",
      "Initial form follows actual context-64k, not configured default",
    );
    const auditContrast = async (scheme) => {
      const values = await page.evaluate(() => {
        const canvas = document.createElement("canvas").getContext("2d");
        const rgba = (color) => {
          canvas.clearRect(0, 0, 1, 1);
          canvas.fillStyle = color;
          canvas.fillRect(0, 0, 1, 1);
          return [...canvas.getImageData(0, 0, 1, 1).data].map((v, i) =>
            i === 3 ? v / 255 : v,
          );
        };
        const blend = (a, b) =>
          a.slice(0, 3).map((value, i) => value * a[3] + b[i] * (1 - a[3]));
        const lum = (rgb) =>
          rgb
            .map((value) => value / 255)
            .map((v) =>
              v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4,
            )
            .reduce(
              (sum, value, i) => sum + value * [0.2126, 0.7152, 0.0722][i],
              0,
            );
        return [
          ".brand h1",
          ".node-role",
          ".fleet-model",
          ".active-model",
          ".active-preset",
          ".draft-state",
          ".selection-controls label",
          ".metric-detail",
          ".chart-axis",
          ".sample-age",
          ".primary-button",
          ".stop-button",
          ".node-status-line .badge",
        ].map((selector) => {
          const element = document.querySelector(selector);
          let background = rgba(
            getComputedStyle(document.documentElement).backgroundColor,
          ).slice(0, 3);
          const chain = [];
          for (let e = element; e; e = e.parentElement) chain.unshift(e);
          for (const e of chain)
            background = blend(
              rgba(getComputedStyle(e).backgroundColor),
              background,
            );
          const foreground = blend(
              rgba(getComputedStyle(element).color),
              background,
            ),
            a = lum(foreground),
            b = lum(background);
          return {
            selector,
            ratio: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05),
          };
        });
      });
      assert.ok(
        values.every((value) => value.ratio >= 4.5),
        JSON.stringify({ scheme, values }),
      );
      contrast.push({ scheme, values });
    };
    for (const [width, height] of [
      [1920, 1080],
      [1440, 900],
      [1366, 768],
      [768, 1024],
      [375, 812],
    ]) {
      await page.setViewportSize({ width, height });
      await page.evaluate(() => scrollTo(0, 0));
      const inference = await page.locator(".env-card").boundingBox(),
        metrics = await page.locator(".metrics-panel").boundingBox();
      if (width >= 1000) {
        assert.ok(
          metrics.x > inference.x + inference.width,
          "Metrics beside inference",
        );
        assert.ok(Math.abs(metrics.y - inference.y) < 3);
      } else
        assert.ok(
          metrics.y >= inference.y + inference.height,
          "Compact screens stack inference above resources",
        );
      const model = await page
        .locator(".running-now .active-model")
        .boundingBox();
      assert.ok(
        model.y + model.height < height,
        "Current model is in first viewport",
      );
      geometries.push({ width, height, inference, metrics });
      await shot(`ready-${width}x${height}-dark`);
    }
    await page.setViewportSize({ width: 1440, height: 900 });
    await auditContrast("dark");
    await page.emulateMedia({ colorScheme: "light" });
    await auditContrast("light");
    await shot("ready-1440x900-light");
    await page.setViewportSize({ width: 375, height: 812 });
    await shot("ready-375x812-light");
    await page.emulateMedia({ colorScheme: "dark" });
    await page.setViewportSize({ width: 1366, height: 768 });
    // Stopped, unknown and reachable are not interchangeable. No fake loaded selection.
    awaitedId = "1";
    await select("1");
    assert.match(
      await page.locator(".running-now").innerText(),
      /stopped.*No model loaded/s,
    );
    assert.equal(
      await page.locator(".env-card .primary-button").innerText(),
      "Start inference",
    );
    await shot("stopped-1366x768-dark");
    awaitedId = "2";
    await select("2");
    assert.match(
      await page.locator(".running-now").innerText(),
      /unknown.*No active model confirmed/s,
    );
    assert.equal(
      await page.locator(".env-card .primary-button").isEnabled(),
      true,
    );
    await shot("unknown-1366x768-dark");
    awaitedId = "0";
    await select("0");
    // Fresh status and zero compute remain meaningful without GPU telemetry.
    scenario = "unavailable";
    clock += 2000;
    await refresh();
    assert.equal(
      await page.locator(".metric-value").first().innerText(),
      "0.0%",
    );
    assert.match(
      await page.locator(".gpu-unavailable").innerText(),
      /Unsupported/,
    );
    assert.equal(await page.locator("[role=meter]").count(), 2);
    await shot("gpu-unavailable-cpu-zero");
    scenario = "normal";
    clock += 2000;
    await refresh();
    // Transport may disconnect while status reads still verify every node.
    sseDisconnected = true;
    for (const stream of streams) stream.end();
    await page.getByText("SSE disconnected", { exact: true }).waitFor();
    assert.equal(await page.locator(".node-indicator-online").count(), 3);
    assert.equal(
      await page.locator(".env-card .primary-button").isEnabled(),
      true,
    );
    await shot("sse-disconnected-node-reachable");
    sseDisconnected = false;
    await page.reload();
    await page.getByText("SSE connected", { exact: true }).waitFor();
    // Every new context preserves server/clock observations; no stale values are re-labelled live.
    failInventory = true;
    for (const stream of streams)
      stream.write("event: metrics_changed\ndata: {}\n\n");
    await page.locator(".inventory-alert").waitFor();
    assert.equal(
      await page.locator(".env-card button:not(:disabled)").count(),
      0,
    );
    assert.equal(await page.locator(".metrics-stale").count(), 1);
    assert.equal(await page.locator(".fleet-row-active").count(), 0);
    await shot("inventory-stale");
    failInventory = false;
    clock += 2000;
    await refresh();
    await page.locator(".env-card .primary-button:enabled").waitFor();
    // Scalable keyboard navigation, long names and independent drafts (zero commands).
    count = 9;
    clock += 2000;
    await refresh();
    const search = page.getByRole("searchbox", { name: "Find workstation" });
    assert.equal(
      await page.locator('.node-chip[tabindex="0"]').count(),
      1,
      "Fleet uses one tab stop plus arrow navigation",
    );
    await search.fill("gpu-worker-8");
    assert.equal(await page.locator(".node-chip").count(), 1);
    assert.equal(
      await page.locator(".node-header h2").innerText(),
      "tuf-env",
      "Filtering alone never retargets the workspace",
    );
    awaitedId = "8";
    await select("8");
    assert.equal(await page.locator(".node-header h2").innerText(), name("8"));
    await search.fill("");
    await page.locator('.node-chip[data-node-id="0"]').focus();
    await page.keyboard.press("End");
    assert.equal(
      await page
        .locator('.node-chip[data-node-id="8"]')
        .getAttribute("aria-pressed"),
      "true",
    );
    await page
      .getByRole("combobox", { name: "Model", exact: true })
      .selectOption("long");
    assert.equal(
      await page.locator(".primary-button").innerText(),
      "Switch model",
    );
    await select("0");
    await select("8");
    assert.equal(
      await page
        .getByRole("combobox", { name: "Model", exact: true })
        .inputValue(),
      "long",
    );
    await shot("fleet-nine-long-names");
    await page.setViewportSize({ width: 375, height: 812 });
    await page.waitForTimeout(100);
    const selectedCard = await page
      .locator('.node-chip[data-node-id="8"]')
      .boundingBox();
    const fleetBounds = await page.locator(".node-summary-bar").boundingBox();
    assert.ok(
      selectedCard.x >= fleetBounds.x - 1 &&
        selectedCard.x + selectedCard.width <=
          fleetBounds.x + fleetBounds.width + 1,
      "Selected card stays visible after responsive resize",
    );
    await shot("fleet-nine-mobile-long-names");
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.locator('.node-chip[data-node-id="8"]').focus();
    await shot("keyboard-focus");
    await page.emulateMedia({ forcedColors: "active" });
    await shot("forced-colors");
    await page.emulateMedia({ forcedColors: "none" });
    assert.equal(
      await page.evaluate(
        () => matchMedia("(prefers-reduced-motion: reduce)").matches,
      ),
      true,
    );
    await search.fill("gpu-worker-8");
    count = 3;
    awaitedId = "0";
    clock += 2000;
    await refresh();
    await page
      .getByText("Selected node unavailable", { exact: true })
      .waitFor();
    assert.equal(
      await search.isVisible(),
      true,
      "An active search stays clearable when inventory shrinks",
    );
    assert.equal(
      await page.locator(".env-card").count(),
      0,
      "Removing a selected node never silently retargets commands",
    );
    await search.fill("");
    await select("0");
    await page.locator(".env-card .primary-button").waitFor();
    assert.equal(intercepted, 0);
    assert.equal(networkMutations, 0);
    assert.deepEqual(errors, []);
    assert.deepEqual(
      consoleErrors.filter(
        (message) => !/Failed to load resource|net::ERR_/.test(message),
      ),
      [],
      "No unexpected JavaScript console errors",
    );
    const evidence = {
      result: "passed",
      provenance:
        "Isolated synthetic API fixtures with actual timestamped browser collection; no production telemetry or workload validation",
      screenshots,
      geometries,
      contrast,
      interceptedMutations: intercepted,
      networkMutations,
      pageErrors: errors,
      expectedNetworkConsoleErrors: consoleErrors.filter((message) =>
        /Failed to load resource|net::ERR_/.test(message),
      ),
      unexpectedConsoleErrors: consoleErrors.filter(
        (message) => !/Failed to load resource|net::ERR_/.test(message),
      ),
      checks: [
        "1920/1440/1366 desktop, tablet and mobile375",
        "side-by-side vs stacked workspace",
        "independent node/container/inference states",
        "current selection follows active preset",
        "real 60s sample collection",
        "multi GPU allocation vs compute",
        "unavailable GPU vs genuine CPU zero",
        "SSE disconnection independent from verified status",
        "inventory failure commands blocked cached metrics",
        "nine nodes, search, keyboard and long names",
        "stable drafts, no navigation mutations",
        "dark/light representative contrast >=4.5",
        "reduced motion, forced colors and keyboard focus",
      ],
    };
    fs.writeFileSync(
      path.join(out, "console-evidence.json"),
      JSON.stringify(evidence, null, 2),
    );
    console.log(JSON.stringify(evidence, null, 2));
    await context.close();
  } finally {
    await browser.close();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
})().catch((error) => {
  console.error(error);
  server.closeAllConnections();
  server.close();
  process.exitCode = 1;
});
