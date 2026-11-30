import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFile, mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const [destination, platform] = process.argv.slice(2);
const formats = {
  "macos-arm64": { bundler: "dmg", extension: ".dmg", cli: "agentmail" },
  "windows-x64": { bundler: "nsis", extension: ".exe", cli: "agentmail.exe" },
};
if (!destination || !Object.hasOwn(formats, platform)) {
  throw new Error("Usage: node tools/stage-release.mjs <destination> <macos-arm64|windows-x64>");
}
const { bundler, extension, cli } = formats[platform];
const { version } = JSON.parse(await readFile(new URL("../package.json", import.meta.url), "utf8"));
const release = fileURLToPath(new URL("../src-tauri/target/release/", import.meta.url));
const bundle = join(release, "bundle", bundler);
const packages = (await readdir(bundle)).filter(name => name.endsWith(extension)).sort();
if (packages.length !== 1) {
  throw new Error(`Expected one ${extension} package in ${bundle}, found ${packages.length}`);
}

const cliPath = join(release, cli);
const cliVersion = execFileSync(cliPath, ["--version"], { encoding: "utf8" }).trim();
if (cliVersion !== `agentmail ${version}`) throw new Error(`CLI version does not match app metadata: ${cliVersion}`);
if (!packages[0].includes(`_${version}_`)) throw new Error(`Installer version does not match app metadata: ${packages[0]}`);

await mkdir(destination, { recursive: true });
const files = [[join(bundle, packages[0]), packages[0]], [cliPath, cli]];
const lines = [];
for (const [source, name] of files) {
  const target = join(destination, name);
  await copyFile(source, target);
  const checksum = createHash("sha256").update(await readFile(target)).digest("hex");
  lines.push(`${checksum}  ${name}`);
}
await copyFile(new URL("../LICENSE", import.meta.url), join(destination, "LICENSE"));
await writeFile(join(destination, "SHA256SUMS.txt"), lines.join("\n") + "\n");
