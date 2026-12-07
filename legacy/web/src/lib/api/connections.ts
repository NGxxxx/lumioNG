import { invoke } from "@tauri-apps/api/core";
import type { Environment } from "../domain/environment";
import type { McpAccess } from "../domain/mcp";

export interface ConnectionInput {
  label: string;
  scheme: string; // "mongodb" | "mongodb+srv"
  host: string;
  port: number | null;
  authMethod: string; // "none" | "password" | "x509" | "ldap" | "aws" | "kerberos" | "oidc"
  user: string;
  passwordEnc: string;
  authSource: string;
  replicaSet: string;
  tls: boolean;
  extraOptions: string;
  readOnly: boolean;
  tlsCertificateKeyFile: string;
  tlsCertificateKeyFilePasswordEnc: string;
  sshEnabled: boolean;
  sshHost: string;
  sshPort: number;
  sshUser: string;
  sshAuthMethod: string; // "password" | "key"
  sshPasswordEnc: string;
  sshPrivateKeyPath: string;
  sshPassphraseEnc: string;
  sshLocalPort?: number | null;
  /** "" when unset; files saved before this field existed load as "". */
  environment: Environment;
  /** Hex session color; "" = assigned automatically. */
  color: string;
  /** What MCP clients may do with this connection once open; files saved before this field existed load as "read". */
  mcpAccess: McpAccess;
  /** "none" | "socks5" | "http"; files saved before proxies existed load as "". */
  proxyType: string;
  proxyHost: string;
  proxyPort: number | null;
  proxyUser: string;
  proxyPasswordEnc: string;
  /** MONGODB-AWS optional STS session token. */
  awsSessionTokenEnc: string;
  /** Kerberos (GSSAPI) mechanism properties; "" = driver default. */
  gssapiServiceName: string;
  gssapiServiceRealm: string;
  gssapiCanonicalize: string;
  /** MONGODB-OIDC: "workforce" (browser sign-in) | "workload"; "" (older files) = workforce. */
  oidcMode: string;
  /** Workload only: "azure" | "gcp" | "k8s". */
  oidcEnvironment: string;
  /** Workload only: the audience the token is requested for. */
  oidcTokenResource: string;
}

export interface SavedConnection extends ConnectionInput {
  id: number;
  /** Legacy pre-Phase-E field; present only on un-migrated entries. */
  uri?: string | null;
  /** Epoch millis of the last successful connect; null/undefined if never connected. */
  lastConnectedAt?: number | null;
  /** Its secrets live in the OS credential store rather than connections.json. */
  secretsInKeychain?: boolean;
}

/** Where saved passwords go: the OS credential store, or (none available) the connections file. */
export type SecretStorage = "keychain" | "file";

export async function listConnections(): Promise<SavedConnection[]> {
  return await invoke<SavedConnection[]>("list_connections");
}

export async function saveConnection(
  id: number | null,
  input: ConnectionInput,
  /** "Save without password": also discard secrets the backend is holding sealed for this connection. */
  clearSecrets = false,
): Promise<SavedConnection[]> {
  return await invoke<SavedConnection[]>("save_connection", { id, input, clearSecrets });
}

export async function deleteConnection(id: number): Promise<SavedConnection[]> {
  return await invoke<SavedConnection[]>("delete_connection", { id });
}

export async function touchConnection(id: number): Promise<SavedConnection[]> {
  return await invoke<SavedConnection[]>("touch_connection", { id });
}

export async function getSecretStorage(): Promise<SecretStorage> {
  return await invoke<SecretStorage>("secret_storage");
}
