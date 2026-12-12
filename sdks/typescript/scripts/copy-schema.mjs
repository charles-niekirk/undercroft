// tsc does not emit `.d.ts` inputs, so copy the generated types next to the build.
import { cpSync, mkdirSync } from "node:fs";

mkdirSync("dist/generated", { recursive: true });
cpSync("src/generated/schema.d.ts", "dist/generated/schema.d.ts");
