// Packs a folder of screens into the one file an installed app takes as newer screens
// (src-tauri/src/screens.rs). The file is not signed here: the release's signing step does that for a
// release, the tests with a key of their own.
//
//   node screens-pack.mjs <screens folder> <version of the program> <number> <out file>
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [folder, version, number, out] = process.argv.slice(2);
if (!folder || !version || !(Number(number) > 0) || !out) {
  console.error("screens-pack.mjs <screens folder> <version of the program> <number> <out file>");
  process.exit(1);
}

// The same files give the same bytes: names in one order, nothing of the machine or the hour
const files = {};
const walk = (inside) => {
  for (const entry of readdirSync(join(folder, inside), { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const path = inside ? `${inside}/${entry.name}` : entry.name;
    if (entry.isDirectory()) walk(path);
    else files[path] = readFileSync(join(folder, path)).toString("base64");
  }
};
walk("");
if (!files["index.html"]) {
  console.error(`${folder} holds no index.html`);
  process.exit(1);
}
writeFileSync(out, JSON.stringify({ app: version, number: Number(number), files }) + "\n");
console.log(`${out}: ${Object.keys(files).length} files for version ${version}, number ${number}`);
