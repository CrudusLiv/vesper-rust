# Vesper Privacy Policy

_Last updated: 4 December 2026_

Vesper is a personal desktop assistant that runs on your own Windows PC. It is a personal project,
not a hosted service: there is no Vesper server, account or analytics.

## Google data Vesper uses

When you connect a Google account, Vesper asks for these permissions:

| Scope | Used for |
| --- | --- |
| `calendar.readonly`, `calendar.events` | Reading your upcoming events and adding or removing events you ask for |
| `tasks` | Reading, creating and completing reminders |
| `gmail.readonly` | Summarising and triaging recent email. Vesper never sends, deletes or changes email |

## Where your data goes

- **Stored only on your PC.** OAuth tokens and anything Vesper caches are kept in
  `%APPDATA%\Vesper` on your computer. They are never uploaded to the developer or anyone else.
- **Sent to the AI model you configure.** To answer you, Vesper passes relevant tool results (for
  example an event title or an email subject and snippet) to the `claude` CLI, which sends them to
  Anthropic's API under your own Claude account and
  [Anthropic's privacy policy](https://www.anthropic.com/legal/privacy).
- **Google APIs.** Requests go directly from your PC to Google.

Vesper does not sell, share, or use Google data for advertising, and does not use it to train AI
models. Its use of information received from Google APIs adheres to the
[Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy),
including the Limited Use requirements.

## Removing access

Disconnect at any time at [myaccount.google.com/permissions](https://myaccount.google.com/permissions),
and delete `%APPDATA%\Vesper\google_token*.json` to remove the stored tokens.

## Contact

Questions: open an issue at [github.com/CrudusLiv/vesper-rust](https://github.com/CrudusLiv/vesper-rust/issues).
