import { defineConfig } from "cf/config";

// An assets-only Worker: `cf deploy ./dist` uploads Astro's static build as is. It serves
// npm-reflink.4kshat.dev, a Custom Domain: Cloudflare creates its DNS record and certificate on
// the first deploy, and the 4kshat.dev zone must be in the deploying account. With a domain,
// workers.dev is off.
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
