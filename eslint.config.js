import js from "@eslint/js";
import vitest from "@vitest/eslint-plugin";
import globals from "globals";
import jsxA11y from "eslint-plugin-jsx-a11y";
import reactHooks from "eslint-plugin-react-hooks";
import reactRefresh from "eslint-plugin-react-refresh";
import testingLibrary from "eslint-plugin-testing-library";
import tseslint from "typescript-eslint";
import { defineConfig, globalIgnores } from "eslint/config";

const CONTINUOUS_ANIMATION_CLASS = "/(^|[\\s:!])animate-(pulse|spin|ping|bounce)(?![\\w-])/";
const BUTTON_SIZE_OR_COLOR_CLASS =
  "/(^|[\\s:!])(p[xytrblse]?-|h-|min-h-|max-h-|size-|bg-|text-(?!(left|center|right|start|end|wrap|nowrap|balance|pretty|ellipsis|clip)(?![\\w-])))/";
const BUTTON_CLASS_NAME =
  "JSXOpeningElement[name.name='Button'] > JSXAttribute[name.name='className']";

export default defineConfig([
  globalIgnores(["dist"]),
  {
    files: ["*.{js,ts}", "scripts/**/*.{mjs,ts}"],
    extends: [js.configs.recommended],
    languageOptions: { globals: globals.node },
  },
  {
    files: ["{src,scripts}/**/*.test.{ts,tsx}"],
    plugins: { vitest },
    rules: {
      "vitest/no-focused-tests": "error",
      "vitest/valid-expect": "error",
    },
  },
  {
    files: ["**/*.{ts,tsx}"],
    extends: [js.configs.recommended, tseslint.configs.recommended],
    languageOptions: {
      ecmaVersion: 2020,
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    rules: {
      "@typescript-eslint/no-explicit-any": "off",
      "@typescript-eslint/no-floating-promises": "error",
      "@typescript-eslint/no-misused-promises": "error",
      "@typescript-eslint/no-unsafe-argument": "error",
      "@typescript-eslint/no-unsafe-assignment": "error",
      "@typescript-eslint/no-unsafe-call": "error",
      "@typescript-eslint/no-unsafe-member-access": "error",
      "@typescript-eslint/no-unsafe-return": "error",
    },
  },
  {
    files: ["src/**/*.tsx"],
    ignores: ["src/**/*.test.tsx"],
    plugins: { "jsx-a11y": jsxA11y },
    settings: { "jsx-a11y": { components: { Button: "button", Input: "input", Switch: "input" } } },
    rules: {
      "jsx-a11y/label-has-associated-control": "error",
      "jsx-a11y/aria-props": "error",
      "jsx-a11y/aria-proptypes": "error",
      "jsx-a11y/aria-role": "error",
      "jsx-a11y/aria-unsupported-elements": "error",
      "jsx-a11y/interactive-supports-focus": "error",
    },
  },
  {
    files: ["src/**/*.{ts,tsx}"],
    extends: [reactHooks.configs.flat.recommended, reactRefresh.configs.vite],
    languageOptions: { globals: globals.browser },
    rules: { "react-hooks/set-state-in-effect": "off" },
  },
  {
    files: ["src/**/*.{ts,tsx}"],
    ignores: ["src/observeResize.ts"],
    rules: {
      "no-restricted-globals": [
        "error",
        {
          name: "ResizeObserver",
          message:
            "Use observeResize from src/observeResize.ts so resize callbacks share one flushSync.",
        },
      ],
    },
  },
  {
    files: ["src/**/*.{ts,tsx}"],
    ignores: ["src/**/*.test.{ts,tsx}"],
    rules: {
      "no-restricted-syntax": [
        "error",
        ...[
          `Literal[value=${CONTINUOUS_ANIMATION_CLASS}]`,
          `TemplateElement[value.raw=${CONTINUOUS_ANIMATION_CLASS}]`,
        ].map((selector) => ({
          selector,
          message:
            "Continuous animations repaint every frame. Use motion-pulse-steps or motion-spin-steps from src/index.css.",
        })),
        ...[
          `${BUTTON_CLASS_NAME} Literal[value=${BUTTON_SIZE_OR_COLOR_CLASS}]`,
          `${BUTTON_CLASS_NAME} TemplateElement[value.raw=${BUTTON_SIZE_OR_COLOR_CLASS}]`,
        ].map((selector) => ({
          selector,
          message:
            "Button's own classes can win over these. Use its size and variant props for padding, height, text size and colors.",
        })),
      ],
    },
  },
  {
    files: ["src/**/*.test.tsx"],
    plugins: { "testing-library": testingLibrary },
    rules: {
      "testing-library/await-async-queries": "error",
      "testing-library/await-async-utils": "error",
      "testing-library/no-await-sync-queries": "error",
      "testing-library/no-wait-for-side-effects": "error",
      "testing-library/prefer-find-by": "error",
    },
  },
]);
