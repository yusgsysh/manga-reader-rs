import { describe, expect, it } from "vitest";

// The layer graph is executable now: `domain` is pure business logic, `lib` is
// generic infrastructure, and neither may reach up into UI or transport
// modules. This replaces the prose "dependency direction" section in the old
// frontend README.
const FORBIDDEN: Record<string, string[]> = {
  domain: ["components", "hooks", "pages", "context", "services", "api"],
  lib: ["domain", "components", "hooks", "pages", "context", "services"],
  components: ["pages"],
  hooks: ["pages"],
};

const sources = import.meta.glob("./**/*.{ts,tsx}", {
  eager: true,
  query: "?raw",
  import: "default",
}) as Record<string, string>;

function layerOf(file: string): string {
  return file.replace(/^\.\//, "").split("/")[0];
}

/** Resolve a relative import to a src-relative path (no filesystem access). */
function resolveRelative(fromFile: string, spec: string): string | null {
  if (!spec.startsWith(".")) return null;
  const parts = fromFile.replace(/^\.\//, "").split("/");
  parts.pop();
  for (const part of spec.split("/")) {
    if (part === "." || part === "") continue;
    if (part === "..") {
      if (parts.length === 0) return null;
      parts.pop();
    } else {
      parts.push(part);
    }
  }
  return parts.join("/");
}

const IMPORT = /(?:from\s+|import\s*\()\s*["']([^"']+)["']/g;

describe("source layer boundaries", () => {
  it("keeps domain/lib below UI and transport layers", () => {
    const violations: string[] = [];
    for (const [file, source] of Object.entries(sources)) {
      if (/\.(test|spec)\.(ts|tsx)$/.test(file)) continue;
      const layer = layerOf(file);
      const forbidden = FORBIDDEN[layer];
      if (!forbidden) continue;
      for (const match of source.matchAll(IMPORT)) {
        const targetPath = resolveRelative(file, match[1]);
        if (!targetPath) continue;
        const target = targetPath.split("/")[0];
        if (forbidden.includes(target)) {
          violations.push(
            `${file.replace(/^\.\//, "")} imports ${match[1]} (${layer} -> ${target})`,
          );
        }
      }
    }
    expect(violations).toEqual([]);
  });
});
