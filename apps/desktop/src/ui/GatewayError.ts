export type CredentialIssue = "credentials.unavailable";

export function credentialIssue(error: unknown): CredentialIssue | undefined {
  if ((error instanceof Error ? error.message : error) === "credentials unavailable") {
    return "credentials.unavailable";
  }
}
