import { byRepository, FileChange, totals } from "../../services/chat";

type FolderRow = {
  key: string;
  name: string;
  path: string;
  parents: string[];
  counts: ReturnType<typeof totals>;
};

type FileRow = { file: FileChange; parents: string[] };

export function changedFilesTree(files: FileChange[], multiRepo: boolean) {
  const rows: (FolderRow | FileRow)[] = [];
  const orderedFiles: FileRow[] = [];
  const repositories = byRepository(files);

  function addFolder(
    folder: string,
    name: string,
    prefix: string,
    files: FileChange[],
    parents: string[]
  ) {
    const key = JSON.stringify([folder, prefix]);
    rows.push({ key, name, path: prefix.slice(0, -1) || folder, parents, counts: totals(files) });
    addChildren(folder, prefix, files, [...parents, key]);
  }

  function addChildren(folder: string, prefix: string, files: FileChange[], parents: string[]) {
    const directories = new Map<string, FileChange[]>();
    const leaves: FileChange[] = [];
    for (const file of files) {
      const slash = file.path.indexOf("/", prefix.length);
      if (slash < 0) {
        leaves.push(file);
        continue;
      }
      const name = file.path.slice(prefix.length, slash);
      const children = directories.get(name) ?? [];
      children.push(file);
      directories.set(name, children);
    }
    for (const [name, children] of directories) {
      addFolder(folder, name, prefix + name + "/", children, parents);
    }
    for (const file of leaves) {
      const row = { file, parents };
      rows.push(row);
      orderedFiles.push(row);
    }
  }

  for (const { folder, name, files } of repositories) {
    if (multiRepo || repositories.length > 1) addFolder(folder, name, "", files, []);
    else addChildren(folder, "", files, []);
  }
  return { rows, orderedFiles };
}
