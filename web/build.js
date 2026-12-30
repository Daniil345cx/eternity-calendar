/*! SPDX-License-Identifier: AGPL-3.0-only */

// Bundle the two local modules; keep line breaks to preserve JavaScript semantics.
const interpolation = (await Deno.readTextFile("interpolation.js")).replace(
  /^export /gm,
  "",
);
const app = (await Deno.readTextFile("app.js")).replace(
  /^import\s*\{[^}]*\}\s*from\s*["']\.\/interpolation\.js["'];\s*/,
  "",
);
const minified = [interpolation, app].join("\n").split("\n").map((line) =>
  line.trim()
).filter(Boolean).join("\n");
await Deno.writeTextFile("app.min.js", minified + "\n");
