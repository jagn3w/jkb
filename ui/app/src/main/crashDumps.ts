//! Crash dumps for the Electron smokes, kept on disk and never uploaded.
//
// Measured 2026-12-21 in the land gate: the main process died of SIGTRAP and a renderer of exit code
// 5 (SIGTRAP too), with no GPU or utility process gone first. SIGTRAP is Chromium's deliberate crash
// (a CHECK failure, or an allocator out of memory), and its reason is only in a minidump. So the
// smokes' harness (test/electron-harness.mjs) names a directory in `JKB_APP_CRASH_DUMPS`, and the
// main process starts the crash reporter there, with uploads off, before the app is ready, so the
// main process and every renderer and child it starts are covered.
//
// Playwright's Electron loader runs before this module and appends `--disable-breakpad` to the
// command line; it is removed again here, only when dumps were asked for, so that switch cannot keep
// the reporter from covering the children.
//
// Honoured only in an unpackaged app (the smokes run the checkout's `out/`): the installed app starts
// no crash reporter whatever its environment says.
//
// No Electron import: plain logic, tested without launching Electron.

/** The variable naming the directory the crash reporter writes its dumps under. */
export const CRASH_DUMPS_VAR = "JKB_APP_CRASH_DUMPS";

/** Where to keep crash dumps, or `undefined` for no crash reporter at all. */
export function crashDumpsDir(isPackaged: boolean, env: Readonly<Record<string, string | undefined>>): string | undefined {
  const dir = env[CRASH_DUMPS_VAR]?.trim();
  if (isPackaged || dir === undefined || dir === "") return undefined;
  return dir;
}

/** The parts of Electron's `app` this needs. */
export interface CrashApp {
  setPath(name: "crashDumps", path: string): void;
  readonly commandLine: { removeSwitch(name: string): void };
}

/** The parts of Electron's `crashReporter` this needs. */
export interface CrashReporter {
  start(options: { submitURL: string; uploadToServer: boolean; compress: boolean }): void;
}

/**
 * Start `reporter` writing to `dir` with uploads off. Never throws: a reporter that cannot start
 * costs the dumps, not the app, and says so on stderr. Answers whether it started.
 */
export function startCrashDumps(app: CrashApp, reporter: CrashReporter, dir: string, say: (line: string) => void): boolean {
  try {
    app.commandLine.removeSwitch("disable-breakpad");
    app.setPath("crashDumps", dir);
    reporter.start({ submitURL: "", uploadToServer: false, compress: false });
    say(`code-factory: crash dumps go to ${dir} (uploads off)`);
    return true;
  } catch (e) {
    say(`code-factory: could not start the crash reporter in ${dir}: ${e instanceof Error ? e.message : String(e)}`);
    return false;
  }
}
