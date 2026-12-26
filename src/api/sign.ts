import { call } from "@/api/client";

export interface SignStatus {
  enabled: boolean;
  format: string;
  key: string | null;
  program: string | null;
  allowedSigners: string | null;
  gpgAvailable: boolean;
  sshAvailable: boolean;
}

export interface SignSignature {
  status: string;
  label: string;
  signer: string | null;
  key: string | null;
  fingerprint: string | null;
  output: string;
}

export function signStatus(repoId: number) {
  return call<SignStatus>("sign_status", { id: repoId });
}

export function signVerify(repoId: number, sha: string) {
  return call<SignSignature>("sign_verify", { id: repoId, sha });
}

export function signConfigure(
  repoId: number,
  enabled: boolean,
  format: string,
  key: string | null,
) {
  return call<SignStatus>("sign_configure", { id: repoId, enabled, format, key });
}
