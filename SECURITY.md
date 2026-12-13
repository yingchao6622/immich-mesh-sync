# Security Policy / 安全策略

## Supported Versions / 支持版本

| Version | Supported |
| --- | --- |
| `0.11.x` (latest) | ✅ Yes |
| `< 0.11.0` | ❌ Please upgrade to the latest release |

## Reporting a Vulnerability / 报告安全漏洞

Please **do not** report security vulnerabilities (such as authentication bypass, path traversal, or token exposure) via public GitHub Issues.

请**勿**在公开 Issue 中直接披露安全漏洞（如鉴权绕过、路径穿越、密钥泄露等）：

1. Prefer opening a private advisory via **GitHub Security → Report a vulnerability** on this repository.
   请优先通过本仓库 **Security → Report a vulnerability** 提交私密安全报告。
2. Include affected version, reproduction steps, and potential impact. We will acknowledge and address verified issues promptly.

## Deployment Security Best Practices / 自托管安全建议

- Generate a separate `ADMIN_TOKEN` for the Web dashboard. An empty value gives the sync token administrator privileges. Keep database backups and exported reports private.
- Always generate a high-entropy random `SYNC_TOKEN` (e.g. `openssl rand -hex 32`).
- Keep the Coordinator port (`8090`) on your private LAN / VPN (e.g. Tailscale / WireGuard), or place it behind an HTTPS reverse proxy when accessed remotely.
- Use a dedicated scoped Immich API Key rather than sharing admin credentials across unrelated services.
