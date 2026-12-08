import * as esbuild from "esbuild"
import path from "node:path"
const shims = {
  "react": "module.exports = window.React",
  "react-dom": "module.exports = window.ReactDOM",
  "react-dom/client": "module.exports = window.ReactDOM",
  "react/jsx-runtime": `const R = window.React;
function jsx(type, props, key) { return R.createElement(type, key === undefined ? props : Object.assign({}, props, { key })) }
module.exports = { jsx, jsxs: jsx, Fragment: R.Fragment }`,
}
const header = process.argv[2]
await esbuild.build({
  entryPoints: ["src/bundle-entry.ts"], bundle: true, minify: true, format: "iife", globalName: "Pixy", target: "es2020",
  jsx: "automatic", outfile: "dist/bundle.js", legalComments: "none", banner: { js: header },
  define: { "process.env.NODE_ENV": '"production"' }, alias: { "@": path.resolve("src") },
  plugins: [{ name: "globals", setup(b) {
    b.onResolve({ filter: /^(react|react-dom|react-dom\/client|react\/jsx-runtime)$/ }, (a) => ({ path: a.path, namespace: "g" }))
    b.onLoad({ filter: /.*/, namespace: "g" }, (a) => ({ contents: shims[a.path], loader: "js" }))
  } }],
})
