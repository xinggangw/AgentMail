import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const binary = fileURLToPath(new URL(
  "../../src-tauri/target/debug/agentmail-app" + (process.platform === "win32" ? ".exe" : ""),
  import.meta.url,
));
const child = spawn(binary, { stdio: "inherit" });
const timer = setTimeout(() => {
  child.kill();
  console.error("The native WebView did not report success within 30 seconds.");
  process.exitCode = 1;
}, 30_000);
child.once("error", (error) => {
  clearTimeout(timer);
  console.error(error);
  process.exitCode = 1;
});
child.once("exit", (code) => {
  clearTimeout(timer);
  if (code !== 0) {
    console.error(`The native WebView smoke test exited with ${code}.`);
    process.exitCode = 1;
  } else {
    console.log("Native WebView, theme, window controls and dialog focus passed.");
  }
});
