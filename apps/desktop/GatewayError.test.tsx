import { expect, test } from "nsh/test";
import { credentialIssue } from "./src/ui/GatewayError";

test("credentialIssue classifies exact string and Error instances", () => {
  for (const input of [
    "credentials unavailable",
    new Error("credentials unavailable"),
    new TypeError("credentials unavailable"),
  ]) {
    expect(credentialIssue(input)).toBe("credentials.unavailable");
  }
});

test("credentialIssue ignores non-Error values, casing changes, and near-match strings", () => {
  const nonErrors: unknown[] = [
    undefined, null, 0, false, true, Symbol("credentials unavailable"),
    { message: "credentials unavailable" },
    ["credentials unavailable"],
    { toString: () => "credentials unavailable" },
  ];
  for (const input of nonErrors) expect(credentialIssue(input)).toBeUndefined();

  const nonMatchingStrings = [
    "", "Credentials unavailable", "CREDENTIALS UNAVAILABLE",
    " credentials unavailable", "credentials unavailable ", "credentials unavailable\n",
    "credentials  unavailable", "credentials.unavailable", "credentials_unavailable",
    "credentials-unavailable", "credential unavailable", "credentials unavailable.",
  ];
  for (const text of nonMatchingStrings) {
    expect(credentialIssue(text)).toBeUndefined();
    expect(credentialIssue(new Error(text))).toBeUndefined();
  }
});
