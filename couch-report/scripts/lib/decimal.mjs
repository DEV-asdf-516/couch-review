const abs = (x) => (x < 0n ? -x : x);
const gcd = (a, b) => {
  let x = abs(a);
  let y = abs(b);
  while (y) [x, y] = [y, x % y];
  return x;
};

function fraction(n, d) {
  if (d === 0n) throw new RangeError('division by zero');
  const sign = d < 0n ? -1n : 1n;
  const g = gcd(n, d) || 1n;
  return { n: (sign * n) / g, d: (sign * d) / g };
}

export function parseDecimal(text) {
  const match = /^(-?)(\d+)(?:\.(\d+))?$/.exec(text);
  if (!match) throw new SyntaxError(`not a decimal: ${text}`);
  const digits = BigInt(match[2] + (match[3] ?? ''));
  return fraction(match[1] ? -digits : digits, 10n ** BigInt(match[3]?.length ?? 0));
}

export const isZero = (a) => a.n === 0n;
export const add = (a, b) => fraction(a.n * b.d + b.n * a.d, a.d * b.d);
export const sub = (a, b) => fraction(a.n * b.d - b.n * a.d, a.d * b.d);
export const mul = (a, b) => fraction(a.n * b.n, a.d * b.d);
export const div = (a, b) => fraction(a.n * b.d, a.d * b.n);
export const equal = (a, b) => a.n === b.n && a.d === b.d;

export function roundDecimal(value, places, mode) {
  const scale = 10n ** BigInt(places);
  const scaled = value.n * scale;
  let q = scaled / value.d;
  const twice = abs(scaled % value.d) * 2n;
  const away = twice > value.d || (twice === value.d && (mode === 'half-up' || abs(q) % 2n === 1n));
  if (away) q += value.n < 0n ? -1n : 1n;
  const digits = abs(q).toString().padStart(places + 1, '0');
  const body = places ? `${digits.slice(0, -places)}.${digits.slice(-places)}` : digits;
  return q < 0n ? `-${body}` : body;
}
