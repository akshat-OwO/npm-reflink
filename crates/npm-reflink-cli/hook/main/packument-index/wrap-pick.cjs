function wrapPickManifest(pk, pickPaths) {
  const { normalizeBin } = pk;
  let pickWrapped = false;
  for (const pickPath of pickPaths) {
    let origPick;
    try {
      origPick = require(pickPath);
    } catch {
      continue;
    }
    if (typeof origPick !== 'function') {
      continue;
    }
    if (origPick.npmReflinkPackumentIndex) {
      pickWrapped = true;
      continue;
    }
    const wrappedPick = cachePicks((packument, wanted, opts) => {
      const idxState =
        packument && typeof packument === 'object' ? indexedPackuments.get(packument) : null;
      if (!idxState) {
        return origPick(packument, wanted, opts);
      }
      let pickedStandIn;
      try {
        pickedStandIn = origPick(idxState.getStandIn(true), wanted, opts);
      } catch (err) {
        if (err !== STANDIN_NEEDS_FULL) {
          throw err;
        }
        pickedStandIn = origPick(idxState.getStandIn(false), wanted, opts);
      }
      const meta = pickedStandIn && pickedStandIn[STANDIN_META];
      if (!meta) {
        idxState.hydrateFullSync(true);
        return origPick(packument, wanted, opts);
      }
      const realManifest = idxState.loadVersion(meta.col, meta.entry);
      if (idxState.isHydrated()) {
        return origPick(packument, wanted, opts);
      }
      if (pickedStandIn !== meta.orig) {
        const copy = { ...realManifest };
        for (const k of Object.keys(pickedStandIn)) {
          if (!Object.hasOwn(meta.orig, k)) {
            copy[k] = pickedStandIn[k];
          }
        }
        return normalizeBin(copy);
      }
      return normalizeBin(realManifest);
    });
    Object.assign(wrappedPick, origPick);
    wrappedPick.npmReflinkPackumentIndex = true;
    if (require.cache[pickPath]) {
      require.cache[pickPath].exports = wrappedPick;
      pickWrapped = true;
    }
  }
  return pickWrapped;
}
