import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
    plugins: [react()],
    test: {
        environment: "jsdom",
        include: ["src/**/*.test.{ts,tsx}"],
        // These suites use node:test and run via `node --test` (see the
        // `test` script); vitest must not collect them a second time.
        exclude: [
            "**/node_modules/**",
            "**/dist/**",
            "src/logMask.test.ts",
            "src/pages/overviewSync.test.ts",
            "src/i18n/i18n.test.ts",
            "src/updateHelpers.test.ts",
            "src/frontendLogic.test.ts",
        ],
    },
});
