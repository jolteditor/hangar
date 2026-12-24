use anyhow::{Context as _, Result};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres};

pub type Transaction = sqlx::Transaction<'static, Postgres>;

/// The database. All that is done with it is in transactions, which see what others have committed, and lock the rows that they
/// decide on.
#[derive(Clone)]
pub struct Db {
    pool: PgPool,
}

impl Db {
    /// Connects, and brings the tables up to date.
    pub async fn open(address: &str) -> Result<Self> {
        let pool = PgPoolOptions::new().connect(address).await.context("Couldn't connect to the database")?;
        sqlx::migrate!().run(&pool).await.context("Couldn't bring the database up to date")?;
        Ok(Self { pool })
    }

    pub async fn begin(&self) -> sqlx::Result<Transaction> {
        self.pool.begin().await
    }
}
