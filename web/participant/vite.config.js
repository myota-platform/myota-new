// The build is a static tree served by nginx. Two settings matter:
//
//   base: '/'        — the app is served from the host root, and the API is on the same
//                      origin under /v1, so every call is a relative path and the bundle
//                      contains no other host.
//   build.target     — 'es2022' rather than the default, so the output does not carry
//                      transpiled padding for browsers this app will never meet.
//
// `test.environment` is jsdom for every suite, including the modules that never touch the
// DOM: a single environment is one less way for a test to pass in one place and fail in
// another, and jsdom costs milliseconds.
import { svelte } from '@sveltejs/vite-plugin-svelte'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [svelte()],
  base: '/',
  // Vitest resolves modules with Node's conditions by default, which picks Svelte's *server*
  // runtime — where `mount` does not exist, and a component test fails with
  // "lifecycle_function_unavailable". A browser condition is also what the production build
  // uses, so naming it here cannot make a test pass against different code.
  resolve: {
    conditions: ['browser'],
  },
  build: {
    target: 'es2022',
    outDir: 'dist',
    emptyOutDir: true,
    // No source maps in the image: a map is a copy of the source with the comments, and
    // the source is already public in the repository.
    sourcemap: false,
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.js'],
  },
})
