import adapter from "@sveltejs/adapter-static";
import { sveltekit } from "@sveltejs/kit/vite";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [
    sveltekit({
      // A single-page app: every route falls back to index.html, which the Rust binary serves
      // for any path without a file extension. The output goes to build/, which the binary
      // embeds (see build.rs).
      adapter: adapter({ pages: "build", assets: "build", fallback: "index.html", precompress: false, strict: true }),
      // SvelteKit's own inline bootstrap script is allowed by hash in a <meta> CSP. Nothing else
      // inline, no other origins. The server adds frame-ancestors, which a <meta> cannot carry.
      csp: {
        mode: "hash",
        directives: {
          "default-src": ["self"],
          "script-src": ["self"],
          "style-src": ["self"],
          // SvelteKit's screen-reader route announcer is styled with a style attribute.
          "style-src-attr": ["unsafe-inline"],
          "img-src": ["self", "data:"],
          "connect-src": ["self"],
          "object-src": ["none"],
          "base-uri": ["none"],
          "form-action": ["none"]
        }
      }
    })
  ],
  server: {
    // `npm run dev` proxies the JSON and SSE to a running `keystone serve`.
    proxy: { "/api": { target: "http://127.0.0.1:7878" } }
  },
  test: {
    include: ["src/**/*.test.ts"],
    environment: "node"
  }
});
