import test from "node:test";
import assert from "node:assert/strict";
import { createReviewDispatcher } from "./independent-review.mjs";

const request = (file = "src/item.py") => ({ hookSpecificOutput: {
  hookEventName: "PreToolUse",
  additionalContext: "HM-REVIEW/1 0123456789abcdef01234567 branches " + file + ":4\nignored"
}});
const ok = { authorized: true, isPrimary: true, isCurrent: () => true, hasEvidence: () => false };

test("quiet inputs, unknown permissions, stale changes and covered paths spend no calls", async () => {
  let calls = 0;
  const spawnReadOnly = () => { calls++ };
  for (const [input, changes, state] of [
    [{}, {}, "quiet"], [request("../x"), {}, "quiet"],
    [request(), {authorized: false}, "unavailable"], [request(), {isPrimary: false}, "unavailable"],
    [request(), {isCurrent: () => false}, "stale"], [request(), {hasEvidence: () => true}, "covered"],
    [request(), {hasEvidence: () => null}, "unavailable"]
  ]) assert.equal((await createReviewDispatcher({...ok, spawnReadOnly, ...changes})(input)).status, state);
  assert.equal(calls, 0);
});

test("one fresh review, result and cost, even when reentered", async () => {
  let calls = 0;
  const dispatch = createReviewDispatcher({...ok, spawnReadOnly: async target => {
    calls++;
    assert.equal(target.file, "src/item.py");
    assert.equal(target.line, 4);
    assert.doesNotMatch(JSON.stringify(target), /ignored/);
    return { status: "finding", evidence: "line 4 drops pending rows", tokens: 37 };
  }});
  const [a,b] = await Promise.all([dispatch(request()), dispatch(request())]);
  assert.equal(calls,1);
  assert.equal(b.status,"duplicate");
  assert.equal(a.tokens,37);
  assert.equal(a.status,"finding");
  assert.ok(a.elapsedMs >= 0);
});

test("a superseded or failed review is not clearance", async () => {
  let current = true;
  const run = createReviewDispatcher({...ok,isCurrent: () => current, spawnReadOnly: () => {
    current = false;
    return {status:"none",tokens:12};
  }});
  const out = await run(request());
  assert.equal(out.status,"stale");
  assert.equal(out.tokens,12);
  for (const spawnReadOnly of [() => { throw Error() }, () => ({status:"finding"}), () => ({})]) {
    const partial = await createReviewDispatcher({...ok,spawnReadOnly})(request());
    assert.equal(partial.status,"incomplete");
    assert.equal(partial.tokens,null);
  }
});
