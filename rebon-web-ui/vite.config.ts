import { readFileSync } from "node:fs";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")) as { version: string };

// The build is committed under `dist/` and embedded into the `rebon`
// binary by `crates/rebon-cli/build.rs`, so `cargo build` never needs
// Node. Output names are fixed (no content hashes) to keep the committed
// diff readable; the server sends `Cache-Control: no-store` anyway.
export default defineConfig({
  plugins: [react()],
  base: "/",
  define: { __APP_VERSION__: JSON.stringify(pkg.version) },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
    assetsDir: "assets",
    rollupOptions: {
      output: {
        entryFileNames: "assets/app.js",
        chunkFileNames: "assets/[name].js",
        assetFileNames: "assets/[name][extname]",
        manualChunks: {
          vendor: ["react", "react-dom", "zustand"],
          markdown: ["marked", "dompurify", "highlight.js/lib/core"],
        },
      },
    },
  },
  server: {
    port: 5173,
    // `pnpm dev` talks to a running `rebon serve` on the default port. The
    // token still has to be presented: open http://localhost:5173/?token=…
    proxy: {
      "/api": { target: "http://127.0.0.1:7700", changeOrigin: false },
      "/ws": { target: "ws://127.0.0.1:7700", ws: true, changeOrigin: false },
      "/healthz": { target: "http://127.0.0.1:7700" },
    },
  },
});
