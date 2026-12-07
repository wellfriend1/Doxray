# OCR API: who may call what (`/api/ocr/v1`)

Read from the code of `wf-ocr` (`auth.rs`, `api.rs`, and each route's handler). Every row below is checked against
`ROUTES` in `crates/wf-ocr/src/lib.rs` by `scripts/ocr-pages-contract-tests.mjs`, and `sdk/contracts/ocr-v1.openapi.json`
describes the same routes.

## The six kinds of caller

| Caller | How it is sent | Notes |
|---|---|---|
| Session | the signed-in browser cookie (`better-auth.session_token`); `wf_org` selects a shared organisation | Browser channel, browser pages. Capped at the FREE plan's per-file limit unless the account is on D1–D3 (or holds a team seat). |
| `ocr_live_` key | `Authorization: Bearer ocr_live_…` | API channel, personal tenant only (a legacy OCR key has no organisation). Scoped; a key made without scopes has all four. |
| `ocr_test_` key | `Authorization: Bearer ocr_test_…` | Same as live, but results are fixed samples and nothing is charged. |
| Developer key (`wf_v2_live.…` / `wf_v2_test.…`) | `Authorization: Bearer wf_v2_…` | The `/api/v2` key. Checked by the shared developer-key code (revocation, IP list, device bans, the "disable API" switch, the tool allow-list must include `ocr-pdf`). A `test` key is a test-mode caller. Scopes map: `documents.process` = `jobs:write`, `documents.read` = `jobs:read`, `usage.read` = `usage:read`, `webhooks.write` = `webhooks:manage`. |
| Organisation key | a developer key that belongs to a shared organisation | The organisation is charged and its jobs are listed there. There is no separate OCR organisation key: this is the developer key above. |
| Guest | no credentials and no `Authorization` header; `wf_studio_guest` cookie | Only on the guest routes below. A guest job needs a passed human check, and OCR is billed in credits, so a guest run is refused with `402 sign_up_required`. |

An `Authorization` header always means "key": a bad key is `invalid_api_key`, never a fallback to the session or a guest.

## Routes

Legend: ✓ accepted, – refused (`403 forbidden`, or `401 invalid_api_key` with no sign-in), scope = what a key needs.
Writes need an `Idempotency-Key` header. Sign-in is one extra row of limits: a per-address read budget on every route, and a
write budget per caller that fails closed while Redis is down.

| Method | Route | Session | `ocr_live_` | `ocr_test_` | Developer / org key | Guest | Scope |
|---|---|---|---|---|---|---|---|
| `GET` | `/api/ocr/v1/health` | open | open | open | open | open | none (no sign-in) |
| `POST` | `/api/ocr/v1/detect` | ✓ | ✓ | ✓ (sample) | ✓ | – | `jobs:write` |
| `GET` | `/api/ocr/v1/jobs` | ✓ | ✓ | ✓ | ✓ | – | `jobs:read` |
| `POST` | `/api/ocr/v1/jobs` | ✓ | ✓ | ✓ (sample) | ✓ | ✓ (human check; credits) | `jobs:write` |
| `GET` | `/api/ocr/v1/jobs/{id}` | ✓ | ✓ | ✓ | ✓ | ✓ (own jobs) | `jobs:read` |
| `DELETE` | `/api/ocr/v1/jobs/{id}` | ✓ | ✓ | ✓ | ✓ | – | `jobs:write` |
| `GET` | `/api/ocr/v1/jobs/{id}/result` | ✓ | ✓ | ✓ | ✓ | ✓ (own jobs) | `jobs:read` |
| `POST` | `/api/ocr/v1/jobs/{id}/cancel` | ✓ | ✓ | ✓ | ✓ | ✓ (own jobs) | `jobs:write` |
| `GET` | `/api/ocr/v1/jobs/{id}/pages/{page}/image` | ✓ | ✓ | ✓ | ✓ | – | `jobs:read` |
| `PATCH` | `/api/ocr/v1/jobs/{id}/documents/{index}/fields` | ✓ | ✓ | ✓ | ✓ | – | `jobs:write` |
| `GET` | `/api/ocr/v1/templates` | ✓ | ✓ | ✓ | ✓ | – | `jobs:read` |
| `POST` | `/api/ocr/v1/templates` | ✓ | ✓ | ✓ | ✓ | – | `jobs:write` |
| `GET` | `/api/ocr/v1/templates/{id}` | ✓ | ✓ | ✓ | ✓ | – | `jobs:read` |
| `PATCH` | `/api/ocr/v1/templates/{id}` | ✓ | ✓ | ✓ | ✓ | – | `jobs:write` |
| `DELETE` | `/api/ocr/v1/templates/{id}` | ✓ | ✓ | ✓ | ✓ | – | `jobs:write` |
| `GET` | `/api/ocr/v1/webhooks` | ✓ | ✓ | ✓ | ✓ | – | `webhooks:manage` |
| `POST` | `/api/ocr/v1/webhooks` | ✓ | ✓ | ✓ | ✓ | – | `webhooks:manage` |
| `DELETE` | `/api/ocr/v1/webhooks/{id}` | ✓ | ✓ | ✓ | ✓ | – | `webhooks:manage` |
| `GET` | `/api/ocr/v1/usage` | ✓ | ✓ | ✓ | ✓ | ✓ (upload cap only) | `usage:read` |
| `GET` | `/api/ocr/v1/settings` | ✓ | – | – | – | – | session only |
| `PATCH` | `/api/ocr/v1/settings` | ✓ | – | – | – | – | session only |
| `GET` | `/api/ocr/v1/consent` | ✓ | – | – | – | – | session only |
| `POST` | `/api/ocr/v1/consent` | ✓ | – | – | – | – | session only |
| `GET` | `/api/ocr/v1/keys` | ✓ | – | – | – | – | session only |
| `POST` | `/api/ocr/v1/keys` | ✓ | – | – | – | – | session only |
| `DELETE` | `/api/ocr/v1/keys/{id}` | ✓ | – | – | – | – | session only |
| `GET` | `/api/ocr/v1/billing/tiers` | ✓ (withdrawn) | – | – | – | – | session only |
| `GET` | `/api/ocr/v1/billing/top-ups` | ✓ (withdrawn) | – | – | – | – | session only |
| `POST` | `/api/ocr/v1/billing/top-ups` | ✓ (withdrawn) | – | – | – | – | session only |
| `GET` | `/api/ocr/v1/billing/plan` | ✓ | – | – | – | – | session only |
| `POST` | `/api/ocr/v1/billing/plan` | ✓ (withdrawn) | – | – | – | – | session only |
| `DELETE` | `/api/ocr/v1/billing/plan` | ✓ | – | – | – | – | session only |
| `POST` | `/api/ocr/v1/billing/webhook` | n/a | n/a | n/a | n/a | n/a | the payment provider's signature (OCR payments secret); answers 404 while OCR is off unless correctly signed |

"withdrawn": while OCR is billed in credits, tiers, top-ups and plan checkout answer `product_withdrawn`.

## Notes

- Templates and page images use the job scopes (`jobs:read` / `jobs:write`); there is no separate template scope.
- Session-only routes (settings, consent, keys, billing) refuse every key with `403 forbidden` so a leaked key can never
  mint keys, change consent or buy anything.
- A key owner who is banned, suspended, deactivated, locked or pending deletion is refused as `invalid_api_key`.
- The website tool route (`POST /api/tools/ocr-pdf/jobs`, `wf-ocr::website`) and the `/api/v2/document-operations` bridge
  (`ocr-pdf`, `wf-platform-server::ocr_operation`) both run on this same OCR service and engine; the tools service never
  runs `ocr-pdf` (the old backend label in `wellfriend-tools-go/internal/routing/service.go` is only a compatibility
  name).
- Guests reach exactly `POST /jobs`, `GET /jobs/{id}`, its result and cancel, and `GET /usage`
  (`api::caller_or_guest`); every other route keeps `api::caller`, which never admits a guest.
