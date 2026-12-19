import assert from "node:assert/strict";
import { test } from "node:test";
import {
  extractMatrixUserId,
  isValidMatrixServerName,
  isValidMatrixUserId,
  normalizeUserId,
  parseInviteUserInput,
  sanitizeSignupUsernameInput,
} from "./matrix.ts";

test("parseInviteUserInput preserves server case and supports ports, IPv6, and encoded matrix.to links", () => {
  assert.equal(parseInviteUserInput("@ann:Dev.EXAMPLE"), "@ann:Dev.EXAMPLE");
  assert.equal(parseInviteUserInput("@ann:dev.example:8448"), "@ann:dev.example:8448");
  assert.equal(parseInviteUserInput("@ann:[2001:db8::1]"), "@ann:[2001:db8::1]");
  assert.equal(parseInviteUserInput("@ann:[2001:db8::1]:8448"), "@ann:[2001:db8::1]:8448");
  assert.equal(parseInviteUserInput("@ann:192.0.2.1:8448"), "@ann:192.0.2.1:8448");
  assert.equal(parseInviteUserInput("@ann+work/ops:Dev.EXAMPLE"), "@ann+work/ops:Dev.EXAMPLE");
  assert.equal(parseInviteUserInput("ann:Dev.EXAMPLE:8448"), "@ann:Dev.EXAMPLE:8448");
  assert.equal(
    parseInviteUserInput("https://matrix.to/#/%40ann%3Adev.example"),
    "@ann:dev.example",
  );
  assert.equal(
    parseInviteUserInput("https://matrix.to/#/%40ann%3ADev.EXAMPLE"),
    "@ann:Dev.EXAMPLE",
  );
  assert.equal(
    parseInviteUserInput("https://matrix.to/#/%40ann%3A%5B2001%3Adb8%3A%3A1%5D%3A8448"),
    "@ann:[2001:db8::1]:8448",
  );
  assert.equal(
    parseInviteUserInput("https://matrix.to/#/@ann:Dev.EXAMPLE?via=example.org"),
    "@ann:Dev.EXAMPLE",
  );
  assert.equal(parseInviteUserInput("matrix:u/ann:Dev.EXAMPLE"), "@ann:Dev.EXAMPLE");
  assert.equal(parseInviteUserInput("matrix:u/ann%3ADev.EXAMPLE:8448"), "@ann:Dev.EXAMPLE:8448");
});

test("parseInviteUserInput rejects invalid IDs, ports, and non-user links", () => {
  assert.equal(parseInviteUserInput(""), null);
  assert.equal(parseInviteUserInput("https://example.org"), null);
  assert.equal(parseInviteUserInput("https://matrix.to/#/!room:example.org"), null);
  assert.equal(parseInviteUserInput("https://matrix.to/#/@ann:example.org/$event"), null);
  assert.equal(parseInviteUserInput("https://matrix.to/#/%ZZ"), null);
  assert.equal(parseInviteUserInput("@ann:example.org:0"), null);
  assert.equal(parseInviteUserInput("@ann:example.org:70000"), null);
  assert.equal(parseInviteUserInput("@ann:2001:db8::1"), null);
  assert.equal(parseInviteUserInput("@:example.org"), null);
  assert.equal(isValidMatrixServerName("[not-ipv6]"), false);
  assert.equal(isValidMatrixUserId(`@${"a".repeat(250)}:example.org`), false);
});

test("normalizeUserId trims without lowercasing distinct server names", () => {
  assert.equal(normalizeUserId(" @ann:Dev.EXAMPLE "), "@ann:Dev.EXAMPLE");
  assert.notEqual(normalizeUserId("@ann:Dev.EXAMPLE"), normalizeUserId("@ann:dev.example"));
});

test("sanitizeSignupUsernameInput preserves + and / in localparts", () => {
  assert.equal(sanitizeSignupUsernameInput("ann+work"), "ann+work");
  assert.equal(sanitizeSignupUsernameInput("Ann+Work/1 extra"), "ann+work/1");
  assert.equal(sanitizeSignupUsernameInput("  jane_doe.1-2=3  "), "jane_doe.1-2=3");
});

test("extractMatrixUserId preserves case, server ports, and bracketed IPv6", () => {
  assert.equal(extractMatrixUserId("@ann:dev.example:8448:DEV"), "@ann:dev.example:8448");
  assert.equal(extractMatrixUserId("@ann:Dev.EXAMPLE:DEV"), "@ann:Dev.EXAMPLE");
  assert.equal(extractMatrixUserId("@ann:[2001:db8::1]:DEV"), "@ann:[2001:db8::1]");
  assert.equal(extractMatrixUserId("@ann:[2001:db8::1]:8448:DEV"), "@ann:[2001:db8::1]:8448");
  assert.equal(extractMatrixUserId("@ann:[2001:db8::1]"), "@ann:[2001:db8::1]");
  assert.equal(extractMatrixUserId("@ann:dev.example:8448"), "@ann:dev.example:8448");
  assert.equal(extractMatrixUserId("@ann:Dev.EXAMPLE|DEV"), "@ann:Dev.EXAMPLE");
  assert.equal(extractMatrixUserId("ann:dev.example:8448:DEV"), "@ann:dev.example:8448");
});
