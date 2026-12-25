use std::collections::BTreeSet;

use anyhow::Context;
use sqlx::{PgPool, postgres::PgPoolOptions};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../storage/migrations");

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be set")?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .context("connect to migration target")?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .context("identify migration target")?;
    let applied = applied_versions(&pool).await?;
    let pending: Vec<i64> = MIGRATOR
        .iter()
        .map(|migration| migration.version)
        .filter(|version| !applied.contains(version))
        .collect();

    let mode = std::env::args().nth(1);
    eprintln!("migration target database={database} pending={pending:?}");
    match mode.as_deref() {
        Some("--plan") => return Ok(()),
        Some("--apply") => {}
        _ => anyhow::bail!("choose exactly one explicit mode: --plan or --apply"),
    }
    MIGRATOR.run(&pool).await.context("apply migrations")?;
    eprintln!("migration complete database={database}");
    Ok(())
}

async fn applied_versions(pool: &PgPool) -> anyhow::Result<BTreeSet<i64>> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    if !exists {
        return Ok(BTreeSet::new());
    }
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT version FROM _sqlx_migrations WHERE success ORDER BY version",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect())
}
