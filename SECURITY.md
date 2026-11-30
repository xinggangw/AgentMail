# Security policy

Report vulnerabilities privately using [GitHub private vulnerability reporting](https://github.com/xinggangw/AgentMail/security/advisories/new) if it is available. If the form is unavailable, open an issue asking for a private contact channel and omit the vulnerability details until a maintainer replies.

Include the affected version and platform, the expected security boundary, and a reproduction with synthetic messages. Keep passwords, app-specific passwords, mail bodies, private addresses, attachments, and complete logs out of public reports.

AgentMail stores mail as readable files so local tools can work with it. Treat the store as sensitive and give agents access only to mail they need. The approval step protects against accidental delivery via the CLI. A process with the same operating-system privileges can access the local store directly. Mailbox credentials are saved using macOS Keychain or Windows Credential Manager when the user selects the remember option.

For troubleshooting, share only the relevant lines from `diagnostics.log`. Older installations may have an `app.log` containing mailbox details. Keep that file private. Account directories, search databases, event journals, screenshots and crash reports can also contain personal data.
