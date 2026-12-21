# Security Policy

## Reporting a vulnerability

Do not open a public issue for a security problem. Use GitHub's private
vulnerability reporting on this repository
(**Security → Report a vulnerability**) so the report stays private until
a fix is ready.

Include: affected version/commit, impact, and a reproduction with
synthetic inputs only — never real API keys, session tokens or user
traffic.

## Scope notes

- The free provider lanes impersonate their official clients' transport
  fingerprint by design; that is documented behavior, not a vulnerability.
- Recordings used for port verification must contain synthetic data only.
  A recording or test fixture containing a real credential is treated as a
  security issue: report it the same way.
