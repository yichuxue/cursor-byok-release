import { lstat } from "fs/promises";
import { Storage } from "nsh";
import { verified } from "./Isolation";

async function database() {
  if (!verified) throw new Error("The isolation guard must run before the database check");
  const path = `${process.dataDir}/gateway`;
  for (let attempt = 0; attempt < 100; attempt++) {
    await new Promise(resolve => setTimeout(resolve, 100));
    try {
      const directory = await lstat(path);
      if (directory.isSymbolicLink() || !directory.isDirectory()) return "unexpected directory";
      const file = await lstat(`${path}/cursor-byok.db`);
      if (file.isSymbolicLink() || !file.isFile()) return "unexpected file";
      if ((directory.mode & 0o777) !== 0o700) return "unexpected permissions";
      if (file.size > 0) return "verified";
    } catch (error) {
      if ((error as { code?: string }).code !== "ENOENT") return "metadata unavailable";
    }
  }
  return "missing database";
}

void database().then(result => Storage.setItem("appkit.database", result));
