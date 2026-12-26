const TEXT_OF_NAME_TAG = new Map([
  [0x0c, 'utf8'],
  [0x13, 'latin1'],
  [0x14, 'latin1'],
  [0x16, 'latin1'],
]);
const OTHER_ROOTS_FLAG = /--use[-_](?:system|openssl)[-_]ca\b/;
const OTHER_ROOTS_VARIABLES = ['NODE_EXTRA_CA_CERTS', 'NODE_USE_SYSTEM_CA'];

function derItem(der, at, limit = der.length, wanted = null) {
  const tag = der[at];
  let start = at + 2;
  let size = der[at + 1];
  if (size > 0x7f) {
    const bytes = size - 0x80;
    size = der.readUIntBE(start, bytes);
    start += bytes;
  }
  const end = start + size;
  if (!(end <= limit) || (wanted !== null && tag !== wanted)) {
    throw new Error('unreadable certificate');
  }
  return { tag, at, start, end };
}

function derItems(der, { start, end }, wanted = null) {
  const items = [];
  for (let at = start; at < end; at = items[items.length - 1].end) {
    items.push(derItem(der, at, end, wanted));
  }
  return items;
}

function certificateNameKey(der, name) {
  return derItems(der, name, 0x31)
    .map((set) =>
      derItems(der, set, 0x30)
        .map((pair) => {
          const [type, value] = derItems(der, pair);
          const encoding = TEXT_OF_NAME_TAG.get(value.tag);
          if (type.tag !== 0x06 || !encoding) {
            throw new Error('unreadable name');
          }
          const text = der.toString(encoding, value.start, value.end);
          const compared = text.trim().replace(/\s+/g, ' ').toLowerCase();
          return `${der.toString('hex', type.start, type.end)}=${JSON.stringify(compared)}`;
        })
        .sort()
        .join('+'),
    )
    .join(',');
}

function certificateNames(der) {
  const certificate = derItem(der, 0, der.length, 0x30);
  const signed = derItem(der, certificate.start, certificate.end, 0x30);
  const fields = derItems(der, signed);
  const issuerAt = fields[0].tag === 0xa0 ? 3 : 2;
  const [issuer, , subject] = fields.slice(issuerAt);
  if (issuer.tag !== 0x30 || subject.tag !== 0x30) {
    throw new Error('unreadable certificate');
  }
  return {
    issuer: certificateNameKey(der, issuer),
    subject: certificateNameKey(der, subject),
  };
}

function mayHaveIssued(roots, presented) {
  try {
    const subjects = new Set(
      roots.map((pem) => {
        const base64 = pem.replace(/-----[^-]+-----/g, '');
        return certificateNames(Buffer.from(base64, 'base64')).subject;
      }),
    );
    const names = presented.map((der) => certificateNames(Buffer.from(der, 'base64')));
    return (
      subjects.size === 0 ||
      names.length === 0 ||
      names.some(({ issuer, subject }) => subjects.has(issuer) || subjects.has(subject))
    );
  } catch {
    return true;
  }
}

function trustsOnlyBuiltInRoots({ env, execArgv, config }) {
  const defines = config && config.target_defaults && config.target_defaults.defines;
  return (
    Array.isArray(defines) &&
    !defines.some((define) => String(define).startsWith('NODE_OPENSSL_CERT_STORE')) &&
    !OTHER_ROOTS_VARIABLES.some((name) => env[name]) &&
    !OTHER_ROOTS_FLAG.test([...execArgv, env.NODE_OPTIONS || ''].join(' '))
  );
}

function isRejectedByBuiltInRoots(presented) {
  return (
    trustsOnlyBuiltInRoots(process) &&
    !mayHaveIssued(require('node:tls').rootCertificates, presented)
  );
}
