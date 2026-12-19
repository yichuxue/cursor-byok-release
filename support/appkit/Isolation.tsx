import { lstat, readdir } from "fs/promises";
import { appInfo, mount, Text } from "nsh";
import { Window } from "nsh/desktop";

export let verified = false;

export async function assertIsolation(expectedId: string, temporary: string) {
  const info = appInfo();
  if (info.development !== true) throw new Error("AppKit isolation requires a development build");
  if (info.id !== expectedId) throw new Error("AppKit isolation requires the temporary app ID");
  const directory = process.dataDir;
  const parent = `${temporary}/`;
  if (!directory?.startsWith(parent) || !/^nsh-test-\d+-\d+$/.test(directory.slice(parent.length))) {
    throw new Error("AppKit data directory must be a direct child of the private temporary directory");
  }
  const entry = await lstat(directory).catch((error: { code?: string }) => {
    if (error.code !== "ENOENT") throw error;
    return null;
  });
  if (entry && (entry.isSymbolicLink() || !entry.isDirectory() || (await readdir(directory)).length)) {
    throw new Error("AppKit requires a fresh empty directory");
  }
  verified = true;
}

export function blocked(error: Error) {
  mount(() => (
    <Window id="main" title="AppKit preflight stopped">
      {() => <Text testID="isolation-blocked">{error.message}</Text>}
    </Window>
  ));
}
