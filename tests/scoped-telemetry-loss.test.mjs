import assert from 'node:assert/strict';
import { createScopedTelemetry } from '../runtime/scoped-telemetry.mjs';
import { recordLoss } from '../runtime/telemetry-loss.mjs';

const c = { count: Number.MAX_SAFE_INTEGER - 1, lowerBound: false };
recordLoss(c);
assert.deepEqual(c, { count: Number.MAX_SAFE_INTEGER, lowerBound: false });
recordLoss(c);
assert.deepEqual(c, { count: Number.MAX_SAFE_INTEGER, lowerBound: true });
recordLoss(c);
assert.deepEqual(c, { count: Number.MAX_SAFE_INTEGER, lowerBound: true });

const t = createScopedTelemetry();
const m = new WebAssembly.Memory({initial: 1});
t.bindMemory(m);
new Uint8Array(m.buffer).set([65, 66, 67]);
assert.equal(t.imports.trace_span_begin(0, 3), 0n);
assert.deepEqual(t.drainWithLoss(), { completed: [], active: 0, loss: {kind:'Exact', count:0} });
t.setEnabled(true);
for (const [off, len] of [[0, 0], [0, 1.5], [0.5, 1], [NaN, 1], [0, NaN], [65536, 1]]) {
  assert.equal(t.imports.trace_span_begin(off, len), 0n);
}
const token = t.imports.trace_span_begin(0, 3);
assert.notEqual(token, 0n);
t.setEnabled(false);
t.imports.trace_span_end(token);
const receipt = t.drainWithLoss();
assert.deepEqual(receipt.loss, {kind:'Exact', count:6});
assert.equal(receipt.completed.length, 1);
assert.equal(receipt.completed[0].operation, 'ABC');
assert.equal(receipt.active, 0);
assert.deepEqual(t.drain(), {completed:[], active:0, dropped:0});
console.log('PASS scoped telemetry host loss and integer bounds');
