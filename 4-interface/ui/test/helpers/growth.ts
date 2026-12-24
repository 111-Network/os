// How the cost of reading a text grows with the text: a measure that holds on a busy box, where a limit in milliseconds does not.

/** CPU time of this process in microseconds: what else runs on the box does not count. */
function cost(f: () => void): number {
  const from = process.cpuUsage();
  f();
  const used = process.cpuUsage(from);
  return used.user + used.system;
}

const FOLD = 64;

/**
 * How much more one text of `size` characters costs than 64 texts of a 64th of it: 1 or less for a parser that is linear in the text, near
 * 64 for a quadratic one, whatever the machine. The smallest of several runs, taken in turn.
 */
export function growth(parse: (text: string) => unknown, shape: (size: number) => string, size: number): number {
  const whole = shape(size);
  const part = shape(size / FOLD);
  let one = Infinity;
  let parts = Infinity;
  for (let run = 0; run < 5; run++) {
    parts = Math.min(parts, cost(() => { for (let i = 0; i < FOLD; i++) parse(part); }));
    one = Math.min(one, cost(() => parse(whole)));
  }
  return one / Math.max(parts, 1);
}

/** Between the two: eight times away from linear, eight times away from quadratic. */
export const LINEAR = 8;

/**
 * How much more `hostile` costs than `harmless`, a text of the same length: what `growth` cannot see, a scan that ends after a fixed window
 * and starts again at every character. Its cost is linear, and the window times too high.
 */
export function weight(parse: (text: string) => unknown, hostile: string, harmless: string): number {
  let one = Infinity;
  let other = Infinity;
  for (let run = 0; run < 5; run++) {
    other = Math.min(other, cost(() => parse(harmless)));
    one = Math.min(one, cost(() => parse(hostile)));
  }
  return one / Math.max(other, 1);
}
