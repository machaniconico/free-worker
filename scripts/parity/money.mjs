// Independent integer oracle. BigInt division truncates toward zero.
function floor(n, d) {
  return n >= 0n ? n / d : -((-n + d - 1n) / d);
}
function rounded(n, d, mode) {
  if (mode === 'ceil') return -floor(-n, d);
  return mode === 'round' ? floor(2n * n + d, 2n * d) : floor(n, d);
}

export function moneyVectors() {
  const cases = [];
  function add(fn, args, result) {
    const value = typeof result === 'bigint' ? Number(result) : result;
    cases.push({ id: cases.length + 1, fn, args, ...(value === undefined ? { error: true } : { expected: value }) });
  }

  const amounts = new Set(Array.from({ length: 2201 }, (_, i) => i));
  for (let k = 0; k <= 12; k++) {
    for (const offset of [-1, 0, 1]) amounts.add(10 ** k + offset);
    for (const unit of [11, 27, 108, 110]) {
      if (k <= 7) amounts.add(Math.floor(10 ** k / unit) * unit);
    }
  }
  for (const a of amounts) {
    for (const x of a ? [a, -a] : [0]) {
      const n = BigInt(x);
      for (const r of [10, 8]) {
        for (const mode of ['floor', 'round', 'ceil']) {
          const args = [x, r, mode];
          const tax = rounded(n * BigInt(r), 100n + BigInt(r), mode);
          add('taxFromInclusive', args, tax);
          add('exclusiveFromInclusive', args, n - tax);
          add('inclusiveFromExclusive', args, n + rounded(n * BigInt(r), 100n, mode));
        }
      }
      add('yearlyToMonthly', [x], rounded(n, 12n, 'round'));
    }
  }
  for (let base = 0; base <= 3_000_000; base += 10000) {
    for (const x of [base - 1, base, base + 1]) {
      const n = BigInt(x);
      add('computeWithholdingTax', [x], n < 0n ? undefined :
        (n + (n > 1000000n ? n - 1000000n : 0n)) * 1021n / 10000n);
    }
  }
  for (const x of [-1000000000001, -1000, -1, 0, 1, 999, 1000, 9999, 10000, 1234567, 1000000000000]) {
    add('formatYen', [x], (x < 0 ? '-¥' : '¥') + String(Math.abs(x)).replace(/\B(?=(\d{3})+(?!\d))/g, ','));
    for (const bps of [-1, 0, 1, 3333, 9999, 10000, 10001]) {
      add('applyBpsFloor', [x, bps], bps < 0 || bps > 10000 ? undefined : BigInt(x) * BigInt(bps) / 10000n);
    }
  }
  for (const lines of [[], [[1100, 2], [500, 3]], [[-1, 2], [1000000000000, 4]]]) {
    add('sumTaxIncluded', [lines], lines.reduce((sum, [p, q]) => sum + BigInt(p) * BigInt(q), 0n));
  }
  return cases;
}
