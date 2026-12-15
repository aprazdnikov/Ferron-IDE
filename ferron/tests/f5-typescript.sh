#!/bin/sh
set -eu

profile=$(CDPATH= cd "$(dirname "$0")/../profiles/typescript" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-web.XXXXXXXX")
cd "$project"
mkdir -p .zed src tests
cp "$profile/settings.json" "$profile/tasks.json" .zed/
cp "$profile/package.json" "$profile/package-lock.json" .
cat > tsconfig.json <<'JSON'
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "NodeNext",
    "allowImportingTsExtensions": true,
    "allowJs": true,
    "noEmit": true,
    "strict": true
  },
  "include": ["src", "tests"]
}
JSON
cat > eslint.config.js <<'JS'
import parser from "@typescript-eslint/parser";

export default [{
  files: ["**/*.js", "**/*.ts"],
  languageOptions: { parser },
  rules: { "no-debugger": "error" }
}];
JS
cat > src/price.ts <<'TS'
export function PriceTag(price: number): string {
  return `Price: ${price}`;
}
TS
cat > tests/price.test.js <<'JS'
import assert from "node:assert/strict";
import test from "node:test";
import { PriceTag } from "../src/price.ts";

test("renders a price", () => {
  assert.equal(PriceTag(42), "Price: 42");
});
JS
npm ci --ignore-scripts --no-audit --no-fund
npm run check
npm test
printf '%s\n' "$project"
