import { defineConfig } from "cf/config";

export default defineConfig({
  worker: {
    name: "npm-reflink",
    compatibilityDate: "2026-12-10",
    assets: {
      htmlHandling: "auto-trailing-slash",
      notFoundHandling: "404-page",
    },
    domains: ["npm-reflink.4kshat.dev"],
  },
});
