# Intercept npm via `NODE_OPTIONS=--require`

Load the hook through `NODE_OPTIONS=--require`. Developers keep running `npm ci` and `npm install`. Scripts and IDEs inherit the hook when they inherit the environment. Unset the variable or set `NPM_REFLINK=0` to return to plain npm.

Other Node processes spend about 0.3 ms checking whether to run the hook.

## Considered options

- A wrapper such as `npm-reflink ci` would require changes to scripts and habits.
- A `PATH` shim would compete with `nvm`, `vp`, `fnm` and `volta`.
- A Git `post-checkout` hook loses its work when `npm ci` clears the tree. A local `core.hooksPath` such as Husky's can also override global hooks.
