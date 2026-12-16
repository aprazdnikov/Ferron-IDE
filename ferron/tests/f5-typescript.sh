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
    "jsx": "react-jsx",
    "jsxImportSource": "preact",
    "noEmit": true,
    "strict": true
  },
  "include": ["src", "tests"]
}
JSON
cat > eslint.config.js <<'JS'
import parser from "@typescript-eslint/parser";

export default [{
  files: ["**/*.js", "**/*.ts", "**/*.tsx"],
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
cat > src/PriceLabel.tsx <<'TSX'
import { PriceTag } from "./price.ts";

export function PriceLabel({ price }: { price: number }) {
  return <strong>{PriceTag(price)}</strong>;
}
TSX
cat > tests/component.test.tsx <<'TSX'
import assert from "node:assert/strict";
import test from "node:test";
import { render } from "preact-render-to-string";
import { PriceLabel } from "../src/PriceLabel.tsx";

test("renders a Preact component", () => {
  assert.equal(render(<PriceLabel price={42} />), "<strong>Price: 42</strong>");
});
TSX
npm ci --ignore-scripts --no-audit --no-fund
npm run check
npm test
if [ "${1:-}" = --desktop ]; then
    node=$(realpath "$(command -v node)")
    set --
    for item in .zed src tests node_modules tsconfig.json package.json eslint.config.js; do
        set -- "$@" -v "$project/$item:/web/$item:ro"
    done
    "$profile/../../tests/f5-desktop.sh" ferron/tests/f5-component.py \
        -v "$node:/tools/node:ro" "$@"
fi
printf '%s
' "$project"
