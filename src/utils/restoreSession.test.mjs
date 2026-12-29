import assert from "node:assert/strict";
import { test } from "node:test";
import { restoreSession } from "./restoreSession.ts";

const unavailable = "PAX_RESTORE_UNAVAILABLE";

test("startup retries the saved session until connectivity returns", async () => {
  const waits = [];
  let calls = 0;
  const id = await restoreSession(async () => {
    if (++calls < 4) throw unavailable;
    return "@alice:example.org";
  }, ({ delayMs, resume }) => {
    waits.push(delayMs);
    resume(true);
    resume(true); // Online and the button can fire together.
  });
  assert.equal(id, "@alice:example.org");
  assert.deepEqual(waits, [1000, 2000, 4000]);
  assert.equal(calls, 4);
});

test("Try again can still restore after automatic retries stop", async () => {
  const waits = [];
  const id = await restoreSession(async () => {
    if (waits.length < 6) throw unavailable;
    return "@alice:example.org";
  }, ({ delayMs, resume }) => {
    waits.push(delayMs);
    resume(true);
  });
  assert.deepEqual(waits, [1000, 2000, 4000, 8000, 16000, null]);
  assert.equal(id, "@alice:example.org");
});

test("manual sign-in stops retries", async () => {
  let calls = 0;
  const id = await restoreSession(async () => {
    calls++;
    throw unavailable;
  }, ({ resume }) => resume(false));
  assert.equal(id, null);
  assert.equal(calls, 1);
});

test("reauthentication and other errors pass directly to the existing login flow", async () => {
  for (const error of ["No saved credentials", "Session revoked", "PAX_CONVERSION_PENDING:pending"]) {
    await assert.rejects(restoreSession(async () => { throw error; }, assert.fail), e => e === error);
  }
});
