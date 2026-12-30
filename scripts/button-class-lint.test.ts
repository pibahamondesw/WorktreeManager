import { expect, it } from "vitest";
import { ESLint, Linter } from "eslint";
import tseslint from "typescript-eslint";

const componentConfig = (await new ESLint().calculateConfigForFile(
  "src/components/ui/Button.tsx"
)) as Linter.Config;
const restrictedSyntax = componentConfig.rules!["no-restricted-syntax"];

function lintMessages(jsx: string) {
  return new Linter()
    .verify(
      `export const view = ${jsx};`,
      {
        files: ["**/*.tsx"],
        languageOptions: {
          parser: tseslint.parser as Linter.Parser,
          parserOptions: { ecmaFeatures: { jsx: true } },
        },
        rules: { "no-restricted-syntax": restrictedSyntax },
      },
      "view.tsx"
    )
    .map((message) => message.message);
}

it.each([
  `<Button className="px-2">Save</Button>`,
  `<Button className="ml-auto h-7">Save</Button>`,
  `<Button className="min-h-7">Save</Button>`,
  `<Button className="text-xs">Save</Button>`,
  `<Button className="text-[0.625rem]">Save</Button>`,
  `<Button className="hover:bg-danger/10">Save</Button>`,
  `<Button className="text-danger">Save</Button>`,
  "<Button className={`${layout} py-1`}>Save</Button>",
  `<Button className={wide ? "px-4" : "ml-auto"}>Save</Button>`,
])("rejects %s", (jsx) => {
  expect(lintMessages(jsx)).toEqual([expect.stringContaining("size and variant props")]);
});

it.each([
  `<Button className="w-full max-w-full justify-center text-left shadow-lg">Save</Button>`,
  `<Button size="sm" className="absolute top-2 right-2">Save</Button>`,
  `<button className="h-7 px-2 text-xs">Save</button>`,
  `<Button><span className="text-xs">Save</span></Button>`,
])("allows %s", (jsx) => {
  expect(lintMessages(jsx)).toEqual([]);
});
