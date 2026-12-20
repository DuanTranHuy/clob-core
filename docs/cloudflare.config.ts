import { defineConfig } from "cf/config";

// The site is a Worker that serves the static build.
export default defineConfig({
  worker: {
    name: "clob-core-docs",
    compatibilityDate: "2026-12-08",
    assets: { notFoundHandling: "404-page" },
  },
});
