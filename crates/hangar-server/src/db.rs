use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Postgres};
use tokio::time::sleep;

/// How long the database may take to start, and how long one attempt to connect may take.
const TIME_TO_START: Duration = Duration::from_secs(60);
const TIME_TO_CONNECT: Duration = Duration::from_secs(10);

const PAUSE: Duration = Duration::from_secs(1);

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
        let start = Instant::now();
        let pool = loop {
            let options = PgPoolOptions::new().acquire_timeout(TIME_TO_CONNECT);
            match options.connect(address).await {
                Ok(pool) => break pool,
                // Both may have been started just now.
                Err(error) if start.elapsed() < TIME_TO_START => log::warn!("Waiting for the database: {error}"),
                Err(error) => return Err(error).context("Couldn't connect to the database"),
            }
            sleep(PAUSE).await;
        };
        sqlx::migrate!().run(&pool).await.context("Couldn't bring the database up to date")?;
        Ok(Self { pool })
    }

    pub async fn begin(&self) -> sqlx::Result<Transaction> {
        self.pool.begin().await
    }
}
