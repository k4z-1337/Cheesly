use cheesly_protocol::LegalDocumentResponse;

pub fn get_legal_document(name: &str) -> Option<LegalDocumentResponse> {
    match name.to_ascii_lowercase().as_str() {
        "terms" | "terms-of-service" => Some(LegalDocumentResponse {
            document: "Terms of Service".into(),
            version: "1.0.0".into(),
            effective_date: "2026-12-13".into(),
            content_markdown: TERMS_OF_SERVICE.into(),
        }),
        "privacy" | "privacy-policy" => Some(LegalDocumentResponse {
            document: "Privacy Policy".into(),
            version: "1.0.0".into(),
            effective_date: "2026-12-13".into(),
            content_markdown: PRIVACY_POLICY.into(),
        }),
        "disclaimer" | "disclaimers" => Some(LegalDocumentResponse {
            document: "Disclaimers".into(),
            version: "1.0.0".into(),
            effective_date: "2026-12-13".into(),
            content_markdown: DISCLAIMERS.into(),
        }),
        "acceptable-use" | "permitted-use" => Some(LegalDocumentResponse {
            document: "Acceptable & Permitted Use Policy".into(),
            version: "1.0.0".into(),
            effective_date: "2026-12-13".into(),
            content_markdown: ACCEPTABLE_USE.into(),
        }),
        _ => None,
    }
}

pub const TERMS_OF_SERVICE: &str = r#"# Cheesly Terms of Service

**Operator:** [ENTITY_NAME]
**Contact:** [CONTACT_EMAIL]
**Governing Law:** [JURISDICTION]
**Effective Date:** 2026-12-13

## 1. Service Description
Cheesly provides a native Windows chessboard analysis desktop client connected to remote Cheesly Engine CPU analysis servers and cryptographically signed software update distribution.

## 2. Accounts, Approval & Access Control
- Access to remote Cheesly Engine analysis requires an authenticated, active session.
- Public self-registrations without an authorized invite code remain in `pending_approval` status until approved by an Administrator.
- Accounts are subject to daily analysis quotas, per-client concurrency limits, and fair-use rate limits.

## 3. Permitted Use & Fair Play
You agree to comply with the Cheesly Acceptable & Permitted Use Policy and the rules and Fair Play policies of any third-party chess platform. Cheesly is strictly a read-only visual analysis and study companion; it never injects code into browsers or automates gameplay.

## 4. Billing & Subscriptions
Paid plan tiers, quotas, and invoices are governed by your selected subscription schedule. Invoices are accessible and exportable from the Client Portal.

## 5. Software Updates
Cheesly automatically checks for cryptographically signed (Ed25519) application updates and applies verified updates cleanly without interrupting active analysis sessions.

## 6. Limitation of Liability
The service is provided "AS IS" without warranties of any kind to the maximum extent permitted by [JURISDICTION].
"#;

pub const PRIVACY_POLICY: &str = r#"# Cheesly Privacy Policy

**Operator:** [ENTITY_NAME]
**Privacy Contact:** [CONTACT_EMAIL]
**Effective Date:** 2026-12-13

## 1. Screen Capture Privacy Guarantee
- **Zero Screenshot Transmission:** All screen capture and chessboard piece recognition execute strictly locally in memory on your Windows device.
- **No Raw Pixels Uploaded:** Cheesly NEVER uploads screenshots, window contents, browser DOM data, URLs, or personal screen pixels to any remote server.
- **Minimal Network Payload:** Only validated chess positions (FEN strings) and analysis parameters (depth, MultiPV, time limit) are transmitted over TLS/WSS to the remote Cheesly analysis server.

## 2. Account & Operational Data Collected
- Account email, display name, Argon2id password hash, plan tier, and daily quota counters.
- Security audit logs (authentication events, IP address, administrative actions).
- Billing invoice records for commercial accounts.

## 3. Local Data Stored on Your Device
Preferences, saved games, calibration profiles, keyboard shortcuts, themes, and your session token are stored locally in `%LOCALAPPDATA%\Cheesly` and preserved across updates.

## 4. Data Deletion Requests
Contact [CONTACT_EMAIL] to request account export or deletion in accordance with applicable privacy regulations in [JURISDICTION].
"#;

pub const DISCLAIMERS: &str = r#"# Cheesly Disclaimers

**Operator:** [ENTITY_NAME]

- **Independent Software:** Cheesly is an independent chess analysis application and is not affiliated with, endorsed by, or sponsored by Chess.com, Lichess, or any third-party chess platform.
- **Remote Engine Architecture:** Cheesly Engine executes exclusively on the remote analysis server over CPU; no chess engine binary is bundled in the Cheesly Windows desktop client.
- **Accuracy Notice:** Visual chessboard recognition depends on screen clarity, board contrast, and calibration profiles. Always verify recognized FEN positions before relying on analytical output.
- **Fair Play Responsibility:** Users are solely responsible for ensuring their use of engine evaluation complies with all applicable platform rules and tournament regulations.
"#;

pub const ACCEPTABLE_USE: &str = r#"# Cheesly Acceptable & Permitted Use Policy

**Operator:** [ENTITY_NAME]
**Compliance Contact:** [CONTACT_EMAIL]

## Permitted Uses
- Post-game review, opening study, endgame training, annotated game analysis, unrated practice, bot practice, and educational coaching where engine assistance is explicitly permitted.

## Prohibited Uses
- Violating any chess platform's Fair Play or anti-cheating rules in rated or competitive games where engine assistance is disallowed.
- Attempting to abuse, flood, reverse-engineer, or bypass server authentication, quotas, rate limits, or update signature verification.
- Reselling or sharing account credentials across unauthorized users.

Accounts found violating this policy may be suspended immediately by an Administrator.
"#;
