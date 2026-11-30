import { readFile, stat, writeFile } from "node:fs/promises";
import { basename } from "node:path";

const [macArtifact, windowsArtifact, destination] = process.argv.slice(2);
if (!macArtifact || !windowsArtifact || !destination) {
  throw new Error("Usage: node tools/update-manifest.mjs <AgentMail.app.tar.gz> <Windows-setup.exe> <latest.json>");
}

const { version } = JSON.parse(await readFile(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const release = `https://github.com/xinggangw/AgentMail/releases/download/v${version}`;
async function record(path, suffix) {
  if (!path.endsWith(suffix) || !(await stat(path)).isFile()) throw new Error(`Missing updater artifact: ${path}`);
  const signature = (await readFile(path + ".sig", "utf8")).trim();
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(signature)) throw new Error(`Invalid updater signature file: ${path}.sig`);
  const decoded = Buffer.from(signature, "base64").toString("utf8");
  const signedVersion = decoded.split(/\r?\n/).find(line => line.startsWith("trusted comment:"))
    ?.split("\t").find(field => field.startsWith("version:"));
  if (signedVersion !== `version:${version}`) throw new Error(`Signature version differs from app version: ${path}`);
  return { signature, url: `${release}/${encodeURIComponent(basename(path))}` };
}

const platforms = {
  "darwin-aarch64": await record(macArtifact, ".app.tar.gz"),
  "windows-x86_64": await record(windowsArtifact, "-setup.exe"),
};
await writeFile(destination, JSON.stringify({ version, pub_date: new Date().toISOString(), platforms }, null, 2) + "\n", { flag: "wx" });
