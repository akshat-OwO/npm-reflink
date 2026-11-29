// Appends the running root lifecycle event so parity checks see which scripts ran, in order.
require('node:fs').appendFileSync('lifecycle.log', `${process.env.npm_lifecycle_event}\n`);
