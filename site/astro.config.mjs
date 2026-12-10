import { defineConfig } from "astro/config";

// A static site. Everything the page needs is inlined into its HTML, so a deploy is a handful
// of files and a page never waits on a second request for its styles.
export default defineConfig({
  output: "static",
  build: {
    inlineStylesheets: "always",
  },
});
