function patchBinLinksFixBin(x) {
  const { npmDir, arboristLib, path, storeExtractedDirs, fs } = x;
  const fixBinPaths = new Set();
  const roots = [npmDir];
  if (arboristLib) {
    roots.push(arboristLib, path.join(arboristLib, 'arborist'));
  }
  for (const root of roots) {
    try {
      fixBinPaths.add(require.resolve('bin-links/lib/fix-bin.js', { paths: [root] }));
    } catch {
    }
  }
  let detachSeq = 0;
  for (const fixBinPath of fixBinPaths) {
    let origFixBin;
    try {
      origFixBin = require(fixBinPath);
    } catch {
      continue;
    }
    if (typeof origFixBin !== 'function' || origFixBin.npmReflinkFixBin) {
      continue;
    }
    const wrappedFixBin = function npmReflinkFixBin(file, ...rest) {
      if (typeof file === 'string') {
        let resolved = path.resolve(file);
        try {
          resolved = fs.realpathSync(resolved);
        } catch {
        }
        let inStoreDest = false;
        for (const prefix of storeExtractedDirs) {
          if (resolved.startsWith(prefix)) {
            inStoreDest = true;
            break;
          }
        }
        let st = null;
        try {
          st = fs.lstatSync(resolved);
        } catch {
        }
        if (st && st.isFile() && st.nlink > 1) {
          const mode = st.mode & 0o777;
          const execMode = 0o777 & ~process.umask();
          const storeFile =
            (mode === 0o444 || mode === 0o555) &&
            (inStoreDest || resolved.split(path.sep).includes('node_modules'));
          if (storeFile && mode === 0o555 && !hasWindowsHashbang(fs, resolved)) {
            return Promise.resolve();
          }
          if (storeFile || (inStoreDest && (mode & execMode) !== execMode)) {
            const dir = path.dirname(resolved);
            let tmp = null;
            let dstFd = null;
            let srcFd = null;
            try {
              for (let attempt = 0; attempt < 10000; attempt += 1) {
                const candidate = path.join(
                  dir,
                  `.npm-reflink-bin-${process.pid}-${++detachSeq}.tmp`,
                );
                try {
                  dstFd = fs.openSync(candidate, 'wx', 0o600);
                  tmp = candidate;
                  break;
                } catch (openErr) {
                  if (openErr && openErr.code === 'EEXIST') {
                    continue;
                  }
                  throw openErr;
                }
              }
              if (dstFd === null) {
                throw new Error('Could not allocate temporary file to detach hardlinked bin');
              }
              srcFd = fs.openSync(resolved, 'r');
              const buf = Buffer.allocUnsafe(64 * 1024);
              let bytesRead;
              while ((bytesRead = fs.readSync(srcFd, buf, 0, buf.length, null)) > 0) {
                let offset = 0;
                while (offset < bytesRead) {
                  offset += fs.writeSync(dstFd, buf, offset, bytesRead - offset);
                }
              }
              if (process.platform !== 'win32' && typeof st.mode === 'number') {
                fs.fchmodSync(dstFd, st.mode & 0o777);
              }
              fs.closeSync(srcFd);
              srcFd = null;
              fs.closeSync(dstFd);
              dstFd = null;
              fs.renameSync(tmp, resolved);
              tmp = null;
            } catch (err) {
              if (srcFd !== null) {
                try {
                  fs.closeSync(srcFd);
                } catch {
                }
              }
              if (dstFd !== null) {
                try {
                  fs.closeSync(dstFd);
                } catch {
                }
              }
              if (tmp !== null) {
                try {
                  fs.unlinkSync(tmp);
                } catch {
                }
              }
              return Promise.reject(err);
            }
          }
        }
      }
      return origFixBin.call(this, file, ...rest);
    };
    wrappedFixBin.npmReflinkFixBin = true;
    if (require.cache[fixBinPath]) {
      require.cache[fixBinPath].exports = wrappedFixBin;
    }
  }
}

function hasWindowsHashbang(fs, file) {
  let fd = null;
  try {
    fd = fs.openSync(file, 'r');
    const buf = Buffer.alloc(2048);
    const length = fs.readSync(fd, buf, 0, buf.length, 0);
    return /^#![^\n]+\r\n/.test(buf.toString('latin1', 0, length));
  } catch {
    return false;
  } finally {
    if (fd !== null) {
      fs.closeSync(fd);
    }
  }
}
