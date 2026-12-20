function createIndexedPackument({
  fs,
  crypto,
  index,
  sha512,
  bodyPath,
  indexPath,
  contentLength,
  onFallback,
  onCorruptBody,
}) {
  const packument = {};
  const engines = Array.isArray(index.engines) ? index.engines : [];
  const loadedVersions = {
    versions: new Map(),
    staged: new Map(),
    restricted: new Map(),
  };
  let fullPackument = null;
  let standIn = null;
  let directStandIn = null;
  let sliceReads = 0;

  function hydrateFullSync(isErrorFallback) {
    if (fullPackument !== null) {
      return fullPackument;
    }
    let raw;
    try {
      raw = fs.readFileSync(bodyPath);
    } catch (err) {
      onCorruptBody(err && err.code);
      throw err;
    }
    const actualSha512 = `sha512-${crypto.createHash('sha512').update(raw).digest('base64')}`;
    if (actualSha512 !== sha512) {
      onCorruptBody('EINTEGRITY');
      try {
        fs.unlinkSync(bodyPath);
      } catch {
      }
      const err = new Error(
        `${sha512} integrity checksum failed when using sha512:` +
          ` wanted ${sha512} but got ${actualSha512}`,
      );
      err.code = 'EINTEGRITY';
      throw err;
    }
    const parsed = JSON.parse(raw.toString('utf8'));
    if (isErrorFallback) {
      onFallback();
    }
    const preserve = (target, map) => {
      if (!target || typeof target !== 'object') {
        return;
      }
      for (const [ver, existing] of map) {
        if (Object.hasOwn(target, ver)) {
          target[ver] = existing;
        }
      }
    };
    preserve(parsed.versions, loadedVersions.versions);
    preserve(parsed.stagedVersions && parsed.stagedVersions.versions, loadedVersions.staged);
    preserve(
      parsed.policyRestrictions && parsed.policyRestrictions.versions,
      loadedVersions.restricted,
    );

    const savedContentLength = Object.hasOwn(packument, '_contentLength')
      ? packument._contentLength
      : undefined;
    for (const k of Object.keys(packument)) {
      delete packument[k];
    }
    for (const k of Object.keys(parsed)) {
      Object.defineProperty(packument, k, {
        value: parsed[k],
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    if (savedContentLength !== undefined) {
      packument._contentLength = savedContentLength;
    }
    fullPackument = parsed;
    indexedPackuments.delete(packument);
    return parsed;
  }

  function fullCollectionOf(parsed, col) {
    if (col === 'versions') {
      return parsed.versions;
    }
    if (col === 'staged') {
      return parsed.stagedVersions && parsed.stagedVersions.versions;
    }
    if (col === 'restricted') {
      return parsed.policyRestrictions && parsed.policyRestrictions.versions;
    }
    return null;
  }

  function loadVersion(col, entry) {
    const ver = entry[0];
    const cache = loadedVersions[col];
    if (cache.has(ver)) {
      return cache.get(ver);
    }
    if (fullPackument !== null) {
      const target = fullCollectionOf(fullPackument, col);
      return target ? target[ver] : undefined;
    }
    if (sliceReads >= PACKUMENT_HYDRATE_THRESHOLD) {
      const parsed = hydrateFullSync(false);
      const target = fullCollectionOf(parsed, col);
      return target ? target[ver] : undefined;
    }
    sliceReads += 1;
    const res = readSliceSync(fs, bodyPath, index.bodySize, entry[1], entry[2], entry[3]);
    if (!res.ok) {
      const parsed = hydrateFullSync(true);
      const target = fullCollectionOf(parsed, col);
      return target ? target[ver] : undefined;
    }
    cache.set(ver, res.value);
    return res.value;
  }

  function buildLazyVersionsObj(entries, col) {
    const obj = {};
    for (const entry of entries) {
      const ver = entry[0];
      Object.defineProperty(obj, ver, {
        enumerable: true,
        configurable: true,
        get() {
          const val = loadVersion(col, entry);
          Object.defineProperty(obj, ver, {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(obj, ver, {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    }
    return obj;
  }

  function defineLazySlice(target, prop, sliceRef, fullGetter) {
    Object.defineProperty(target, prop, {
      enumerable: true,
      configurable: true,
      get() {
        let val;
        if (fullPackument !== null) {
          val = fullGetter(fullPackument);
        } else {
          const res = readSliceSync(
            fs,
            bodyPath,
            index.bodySize,
            sliceRef[0],
            sliceRef[1],
            sliceRef[2],
          );
          if (!res.ok) {
            const parsed = hydrateFullSync(true);
            val = fullGetter(parsed);
          } else {
            val = res.value;
          }
        }
        Object.defineProperty(target, prop, {
          value: val,
          writable: true,
          enumerable: true,
          configurable: true,
        });
        return val;
      },
      set(val) {
        Object.defineProperty(target, prop, {
          value: val,
          writable: true,
          enumerable: true,
          configurable: true,
        });
      },
    });
  }

  function buildLazySubVersionsObj(subIndex, col, topKey) {
    const sub = {};
    const subKeys = Array.isArray(subIndex.keys) ? subIndex.keys : [];
    const subOther = subIndex.other || {};
    for (const k of subKeys) {
      if (k === 'versions' && Array.isArray(subIndex.versions)) {
        Object.defineProperty(sub, 'versions', {
          enumerable: true,
          configurable: true,
          get() {
            const val = buildLazyVersionsObj(subIndex.versions, col);
            Object.defineProperty(sub, 'versions', {
              value: val,
              writable: true,
              enumerable: true,
              configurable: true,
            });
            return val;
          },
          set(val) {
            Object.defineProperty(sub, 'versions', {
              value: val,
              writable: true,
              enumerable: true,
              configurable: true,
            });
          },
        });
      } else if (k === 'message' && Object.hasOwn(subIndex, 'message')) {
        sub.message = subIndex.message;
      } else if (Object.hasOwn(subOther, k)) {
        defineLazySlice(sub, k, subOther[k], (parsed) => parsed[topKey] && parsed[topKey][k]);
      }
    }
    return sub;
  }

  function makeStandInStub(entry, col) {
    const ver = entry[0];
    const deprecated = entry.length >= 5 && entry[4] === 1;
    const engIdx = entry.length >= 6 ? entry[5] : -1;
    const hasAlt = entry.length >= 7;
    const stub = {};
    if (!hasAlt) {
      stub.version = ver;
    } else if (Array.isArray(entry[6]) && entry[6].length === 1) {
      stub.version = entry[6][0];
    }
    if (deprecated) {
      stub.deprecated = true;
    }
    if (engIdx >= 0 && engIdx < engines.length) {
      stub.engines = engines[engIdx];
    }
    stub[STANDIN_META] = { col, entry, orig: stub };
    return stub;
  }

  function buildStandInVersions(entries, col) {
    const out = {};
    for (const entry of entries) {
      out[entry[0]] = makeStandInStub(entry, col);
    }
    return out;
  }

  function buildDirectLookupVersions(entries) {
    const stubs = new Map();
    const needsFull = () => {
      throw STANDIN_NEEDS_FULL;
    };
    return new Proxy(
      {},
      {
        get(target, key) {
          if (typeof key !== 'string') {
            needsFull();
          }
          if (stubs.has(key)) {
            return stubs.get(key);
          }
          for (let i = entries.length - 1; i >= 0; i -= 1) {
            if (entries[i][0] === key) {
              const stub = makeStandInStub(entries[i], 'versions');
              stubs.set(key, stub);
              return stub;
            }
          }
          return target[key];
        },
        has: needsFull,
        ownKeys: needsFull,
        getOwnPropertyDescriptor: needsFull,
        defineProperty: needsFull,
        set: needsFull,
        deleteProperty: needsFull,
        getPrototypeOf: needsFull,
        setPrototypeOf: needsFull,
        isExtensible: needsFull,
        preventExtensions: needsFull,
      },
    );
  }

  function getStandIn(directLookup) {
    if (standIn !== null) {
      return standIn;
    }
    if (directLookup && directStandIn !== null) {
      return directStandIn;
    }
    const obj = {};
    if (Object.hasOwn(index, 'name')) {
      obj.name = index.name;
    }
    if (Object.hasOwn(index, 'distTags')) {
      obj['dist-tags'] = index.distTags;
    }
    if (Object.hasOwn(index, 'time')) {
      obj.time = index.time;
    }
    if (Array.isArray(index.versions)) {
      obj.versions = directLookup
        ? buildDirectLookupVersions(index.versions)
        : buildStandInVersions(index.versions, 'versions');
    }
    if (index.stagedVersions && Array.isArray(index.stagedVersions.versions)) {
      obj.stagedVersions = {
        versions: buildStandInVersions(index.stagedVersions.versions, 'staged'),
      };
    }
    if (index.policyRestrictions) {
      const pr = {};
      if (Object.hasOwn(index.policyRestrictions, 'message')) {
        pr.message = index.policyRestrictions.message;
      }
      if (Array.isArray(index.policyRestrictions.versions)) {
        pr.versions = buildStandInVersions(index.policyRestrictions.versions, 'restricted');
      }
      obj.policyRestrictions = pr;
    }
    if (directLookup) {
      directStandIn = obj;
    } else {
      standIn = obj;
    }
    return obj;
  }

  const other = index.other || {};
  for (const key of index.keys) {
    if (key === 'name' && Object.hasOwn(index, 'name')) {
      packument.name = index.name;
    } else if (key === 'dist-tags' && Object.hasOwn(index, 'distTags')) {
      packument['dist-tags'] = index.distTags;
    } else if (key === 'time' && Object.hasOwn(index, 'time')) {
      packument.time = index.time;
    } else if (key === 'versions' && Array.isArray(index.versions)) {
      Object.defineProperty(packument, 'versions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazyVersionsObj(index.versions, 'versions');
          Object.defineProperty(packument, 'versions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'versions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (key === 'stagedVersions' && index.stagedVersions) {
      Object.defineProperty(packument, 'stagedVersions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazySubVersionsObj(index.stagedVersions, 'staged', 'stagedVersions');
          Object.defineProperty(packument, 'stagedVersions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'stagedVersions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (key === 'policyRestrictions' && index.policyRestrictions) {
      Object.defineProperty(packument, 'policyRestrictions', {
        enumerable: true,
        configurable: true,
        get() {
          const val = buildLazySubVersionsObj(
            index.policyRestrictions,
            'restricted',
            'policyRestrictions',
          );
          Object.defineProperty(packument, 'policyRestrictions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          return val;
        },
        set(val) {
          Object.defineProperty(packument, 'policyRestrictions', {
            value: val,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        },
      });
    } else if (Object.hasOwn(other, key)) {
      defineLazySlice(packument, key, other[key], (parsed) => parsed[key]);
    }
  }

  if (contentLength !== null && Number.isFinite(contentLength)) {
    packument._contentLength = contentLength;
  }

  indexedPackuments.set(packument, {
    getStandIn,
    loadVersion,
    hydrateFullSync,
    isHydrated: () => fullPackument !== null,
  });
  return packument;
}
