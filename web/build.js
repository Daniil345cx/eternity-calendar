// The sources use one statement per line and no multiline strings or comments.
const interpolation = (await Deno.readTextFile('interpolation.js')).replace(/^export /gm, '');
const app = (await Deno.readTextFile('app.js')).replace(/^import .*\n/, '');
const minified = [interpolation, app].join('\n').split('\n').map((line) => line.trim()).filter(Boolean).join(' ');
await Deno.writeTextFile('app.min.js', minified + '\n');
