import { defineConfig } from "cf/config";

// An assets-only Worker: `cf deploy ./dist` uploads Astro's static build as is.
export default defineConfig({
  worker: {
    name: "npm-reflink",
    compatibilityDate: "2026-12-10",
    assets: {
      htmlHandling: "auto-trailing-slash",
      notFoundHandling: "404-page",
    },
  },
});
