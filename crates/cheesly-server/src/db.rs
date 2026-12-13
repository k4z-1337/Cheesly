use cheesly_security::hash_password;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};
use tracing::info;
use uuid::Uuid;

pub async fn init_db(
    database_url: &str,
    initial_admin_email: Option<&str>,
    initial_admin_password: Option<&str>,
) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(20)
        .connect(database_url)
        .await?;

    let schema_statements = [
        r#"
        CREATE TABLE IF NOT EXISTS users (
            id UUID PRIMARY KEY,
            email TEXT NOT NULL UNIQUE,
            display_name TEXT NOT NULL,
            password_hash TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'client',
            status TEXT NOT NULL DEFAULT 'pending_approval',
            plan_tier TEXT NOT NULL DEFAULT 'standard',
            daily_quota INTEGER NOT NULL DEFAULT 500,
            daily_used INTEGER NOT NULL DEFAULT 0,
            quota_reset_date DATE NOT NULL DEFAULT CURRENT_DATE,
            invite_code_used TEXT,
            accepted_terms_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS invite_codes (
            code TEXT PRIMARY KEY,
            max_uses INTEGER NOT NULL DEFAULT 1,
            uses INTEGER NOT NULL DEFAULT 0,
            active BOOLEAN NOT NULL DEFAULT TRUE,
            expires_at TIMESTAMPTZ,
            created_by UUID REFERENCES users(id) ON DELETE SET NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS invoices (
            id UUID PRIMARY KEY,
            invoice_number TEXT NOT NULL UNIQUE,
            user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            amount_cents BIGINT NOT NULL,
            currency TEXT NOT NULL DEFAULT 'USD',
            status TEXT NOT NULL DEFAULT 'open',
            description TEXT NOT NULL,
            period_start TIMESTAMPTZ NOT NULL,
            period_end TIMESTAMPTZ NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS releases (
            id UUID PRIMARY KEY,
            version TEXT NOT NULL,
            channel TEXT NOT NULL,
            platform TEXT NOT NULL,
            sequence BIGINT NOT NULL,
            key_id TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            size_bytes BIGINT NOT NULL,
            artifact_path TEXT NOT NULL,
            manifest_json JSONB NOT NULL,
            mandatory BOOLEAN NOT NULL DEFAULT FALSE,
            active BOOLEAN NOT NULL DEFAULT FALSE,
            published_at TIMESTAMPTZ NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            UNIQUE(version, channel, platform)
        )
        "#,
        r#"
        CREATE INDEX IF NOT EXISTS idx_releases_lookup
            ON releases(channel, platform, active, published_at DESC)
        "#,
        r#"
        CREATE TABLE IF NOT EXISTS audit_logs (
            id BIGSERIAL PRIMARY KEY,
            actor_user_id UUID REFERENCES users(id) ON DELETE SET NULL,
            action TEXT NOT NULL,
            resource TEXT NOT NULL,
            ip_address TEXT,
            details JSONB NOT NULL DEFAULT '{}'::jsonb,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )
        "#,
        r#"
        CREATE INDEX IF NOT EXISTS idx_audit_logs_created_at
            ON audit_logs(created_at DESC)
        "#,
    ];

    for stmt in schema_statements {
        sqlx::query(stmt).execute(&pool).await?;
    }

    // Seed initial admin user ONLY if explicitly configured via server environment and no admin exists yet.
    if let (Some(email), Some(password)) = (initial_admin_email, initial_admin_password) {
        let row = sqlx::query("SELECT COUNT(*) AS cnt FROM users WHERE role = 'admin'")
            .fetch_one(&pool)
            .await?;
        let count: i64 = row.try_get("cnt")?;
        if count == 0 {
            let hash = hash_password(password)
                .map_err(|e| anyhow::anyhow!("initial admin password invalid: {e}"))?;
            let admin_id = Uuid::new_v4();
            sqlx::query(
                r#"
                INSERT INTO users (id, email, display_name, password_hash, role, status, plan_tier, daily_quota)
                VALUES ($1, $2, 'Administrator', $3, 'admin', 'active', 'enterprise', 100000)
                ON CONFLICT (email) DO NOTHING
                "#,
            )
            .bind(admin_id)
            .bind(email.trim().to_ascii_lowercase())
            .bind(hash)
            .execute(&pool)
            .await?;
            info!(email = %email, "Seeded initial Cheesly administrator account");
        }
    }

    Ok(pool)
}

pub async fn record_audit(
    pool: &PgPool,
    actor_user_id: Option<Uuid>,
    action: &str,
    resource: &str,
    ip_address: Option<&str>,
    details: serde_json::Value,
) {
    let _ = sqlx::query(
        r#"
        INSERT INTO audit_logs (actor_user_id, action, resource, ip_address, details)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(actor_user_id)
    .bind(action)
    .bind(resource)
    .bind(ip_address)
    .bind(details)
    .execute(pool)
    .await;
}
