// The server of the demo: what the real one answered, as files, and what a person saves, in their own
// browser. The page around it is the real one, and knows nothing of this.
(() => {
  "use strict";
  const real = window.fetch.bind(window);
  const base = new URL(".", document.baseURI);
  const json = (value, status = 200) =>
    new Response(JSON.stringify(value), { status, headers: { "Content-Type": "application/json" } });
  const data = {};
  const said = (name) => (data[name] ??= real(new URL(`data/${name}.json`, base)).then((res) => res.json()));

  // A packed file, unpacked on its way.
  const unpacked = async (path, type, signal) => {
    const res = await real(new URL(path, base), { signal });
    if (!res.ok) return res;
    return new Response(res.body.pipeThrough(new DecompressionStream("gzip")), { headers: { "Content-Type": type } });
  };

  // --- What a person has here ---

  const kept = (name, value) => {
    try {
      if (value === undefined) return JSON.parse(localStorage.getItem(`emuforge-demo-${name}`) || "null");
      localStorage.setItem(`emuforge-demo-${name}`, JSON.stringify(value));
    } catch {
      // A browser that keeps nothing still plays.
    }
    return null;
  };
  let opened = null;
  const store = () =>
    (opened ??= new Promise((done, failed) => {
      const ask = indexedDB.open("emuforge-demo", 1);
      ask.onupgradeneeded = () => ask.result.createObjectStore("saves", { keyPath: "id", autoIncrement: true });
      ask.onsuccess = () => done(ask.result);
      ask.onerror = () => failed(ask.error);
    }));
  const saves = async (mode, act) => {
    const all = (await store()).transaction("saves", mode).objectStore("saves");
    return new Promise((done, failed) => {
      const ask = act(all);
      ask.onsuccess = () => done(ask.result);
      ask.onerror = () => failed(ask.error);
    });
  };
  const about = ({ id, kind, note, size, at, device, core, build, in_use, picture }) => ({
    id, kind, note, size, sha256: "", at, device, core, build, in_use, picture: Boolean(picture),
  });
  const of = async (game) => {
    const all = await saves("readonly", (s) => s.getAll());
    return all.filter((s) => game === undefined || s.game === game).sort((a, b) => b.at - a.at || b.id - a.id);
  };
  const inUse = async (game, id) => {
    for (const save of await of(game)) {
      if (save.kind === "state" || save.in_use === (save.id === id)) continue;
      await saves("readwrite", (s) => s.put({ ...save, in_use: save.id === id }));
    }
  };
  async function save(game, query, bytes) {
    const is = (name) => query.get(name) || "";
    const old = (await of(game)).find(
      (s) => s.id === Number(is("replaces")) ||
        (is("kind") !== "state" && s.kind === is("kind") && s.session && s.session === is("session")),
    );
    const one = {
      game, kind: is("kind"), note: is("note"), device: is("device"), core: is("core"), build: is("build"),
      session: is("session"), at: Math.floor(Date.now() / 1000), size: bytes.byteLength, bytes, in_use: false,
    };
    if (old) one.id = old.id;
    one.id = await saves("readwrite", (s) => s.put(one));
    if (one.kind !== "state") await inUse(game, one.id);
    return json(about({ ...one, in_use: one.kind !== "state" }));
  }

  // --- What the metadata worker says ---

  const listeners = {};
  const tell = (name, value) => {
    for (const listener of listeners[name] || []) listener({ data: value });
  };
  async function ask(asks) {
    const { facts, no } = await said("meta");
    for (const one of asks) {
      if (one.ask === "cached") {
        for (const game of one.games) for (const id of game.ids) if (facts[id]) tell("meta", facts[id]);
      } else if (no[one.ask]) {
        // What was asked is in the answer, so that the screen that waits knows it.
        const answer = { ...JSON.parse(no[one.ask]) };
        for (const key of Object.keys(answer)) if (key in one) answer[key] = one[key];
        tell("meta", JSON.stringify(answer));
      }
    }
  }
  window.EventSource = class {
    static CLOSED = 2;
    readyState = 1;
    constructor() {
      for (const name of Object.keys(listeners)) delete listeners[name];
      setTimeout(() => {
        tell("hello", "1");
        if (kept("told")) return;
        kept("told", true);
        said("meta").then(({ notice }) => setTimeout(() => tell("meta", notice), 4000));
      });
    }
    addEventListener(name, listener) {
      (listeners[name] ??= []).push(listener);
    }
    close() {}
  };

  // --- The addresses ---

  async function answer(path, query, method, body, signal) {
    const [, of_, id, what] = path.split("/");
    if (path === "api/me") return json(await said("me"));
    if (path === "api/server/info") return json(await said("info"));
    if (path === "api/cores") return json(await said("cores"));
    if (path === "api/cores/coming") return json([]);
    if (path === "api/games") {
      const plays = kept("plays") || {};
      return json((await said("games")).map((g) => ({ ...g, ...plays[g.id] })));
    }
    if (of_ === "cores" && method === "GET") return unpacked(`cores/${id}.wasm.gz`, "application/wasm", signal);
    if (of_ === "games" && what === "rom") return real(new URL(`games/${id}`, base), { signal });
    if (of_ === "games" && what === "files") return json([]);
    if (of_ === "plays") {
      const plays = kept("plays") || {};
      plays[id] = { plays: (plays[id]?.plays || 0) + 1, played: Math.floor(Date.now() / 1000) };
      kept("plays", plays);
      return json({});
    }
    if (of_ === "settings" || of_ === "hotkeys") {
      if (method === "PUT") kept(of_, JSON.parse(body).text);
      return json({ text: kept(of_) || "" });
    }
    if (of_ === "files") {
      if (method !== "PUT") return json(kept("files") || {});
      const files = { ...kept("files"), ...JSON.parse(body) };
      for (const name of Object.keys(files)) if (files[name] === null) delete files[name];
      kept("files", files);
      return json({});
    }
    if (of_ === "meta") {
      setTimeout(() => ask(JSON.parse(new TextDecoder().decode(body))));
      return json({}, 202);
    }
    if (path.endsWith("/saves/latest")) {
      const one = (await of(id)).find((s) => s.kind === query.get("kind") && s.in_use);
      return one ? new Response(one.bytes, { headers: { "x-save": JSON.stringify(about(one)) } }) : new Response(null, { status: 204 });
    }
    if (of_ === "games" && what === "saves") {
      if (method === "POST") return save(id, query, await new Response(body).arrayBuffer());
      return json((await of(id)).map(about));
    }
    if (path === "api/saves") {
      const [games, all] = [await said("games"), await of()];
      return json(games.map((g) => ({
        file: g.id, system: g.system, name: g.file.replace(/\.\w+$/, ""), saves: all.filter((s) => s.game === g.id).map(about),
      })).filter((g) => g.saves.length));
    }
    if (of_ === "saves") {
      const one = await saves("readonly", (s) => s.get(Number(id)));
      if (!one) return json({ error: "there is no such save" }, 404);
      if (what === "use") await inUse(one.game, one.id);
      else if (what === "picture" && method === "PUT") {
        one.picture = await new Response(body).arrayBuffer();
        await saves("readwrite", (s) => s.put(one));
      } else if (what === "picture") return new Response(one.picture, { status: one.picture ? 200 : 404 });
      else if (method === "DELETE") await saves("readwrite", (s) => s.delete(one.id));
      else return new Response(one.bytes);
      return json({});
    }
    return json({ error: "The demo has no server: run emuserver for this" }, 403);
  }

  window.fetch = async (input, init = {}) => {
    const url = new URL(typeof input === "string" ? input : input.url ?? input, document.baseURI);
    const path = url.origin === base.origin && url.pathname.startsWith(base.pathname) ? url.pathname.slice(base.pathname.length) : "";
    if (path === "emuserver_web.wasm") return unpacked("emuserver_web.wasm.gz", "application/wasm", init.signal);
    if (!path.startsWith("api/")) return real(input, init);
    return answer(decodeURIComponent(path), url.searchParams, init.method || "GET", init.body, init.signal);
  };
})();
