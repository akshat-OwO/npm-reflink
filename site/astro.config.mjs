import cloudflare from "@astrojs/cloudflare";
import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://npm-reflink.4kshat.dev",
  output: "server",
  session: false,
  adapter: cloudflare({ imageService: "passthrough" }),
  build: { inlineStylesheets: "always" },
});
