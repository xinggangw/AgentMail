# Configure Gmail and Microsoft 365 OAuth

OAuth is optional at build time. AgentMail shows a provider button after its desktop client is configured. Existing accounts can still use manual IMAP and SMTP settings. The connection test checks IMAP and SMTP independently and does not sign in or send mail.

## Gmail

Create a **Desktop app** OAuth client and configure the Google consent screen for the project's intended audience. Set `AGENTMAIL_GOOGLE_CLIENT_ID` and `AGENTMAIL_GOOGLE_CLIENT_SECRET` when building the app. These are native-client details embedded in the desktop build. Keep the provider's downloaded JSON out of the repository. The redirect uses the loopback IP and an ephemeral port.

AgentMail requests `https://mail.google.com/` because it uses IMAP and SMTP. Test with an account allowed by the consent screen, and complete Google's required verification before enabling the button for public builds.

[Google native desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) · [Gmail IMAP and SMTP scopes](https://developers.google.com/workspace/gmail/imap/xoauth2-protocol)

## Microsoft 365

Register an Entra public desktop client with the redirect `http://localhost/agentmail-oauth` and set `AGENTMAIL_MICROSOFT_CLIENT_ID` at build time. Use an account type compatible with the `common` endpoint and your publishing audience. Add delegated Office 365 Exchange Online permissions `IMAP.AccessAsUser.All` and `SMTP.Send`. AgentMail also requests `offline_access`. For a Microsoft 365 test mailbox, have the tenant admin confirm IMAP, authenticated SMTP and any required consent are enabled.

[Microsoft desktop app registration](https://learn.microsoft.com/en-us/azure/active-directory/develop/scenario-desktop-app-registration) · [Exchange OAuth for IMAP and SMTP](https://learn.microsoft.com/en-us/exchange/client-developer/legacy-protocols/how-to-authenticate-an-imap-pop-smtp-application-by-using-oauth)

## Verify a release candidate

Use a dedicated test mailbox per provider. Check browser consent, cancellation, IMAP sync, SMTP delivery to a controlled inbox, relaunch with remembered authorization, and relaunch after clearing saved credentials. Refresh tokens are saved in the OS credential store only when remembering the login is selected. For provider failures, record the failed step and sanitized error. Keep tokens and callback URLs out of reports.
