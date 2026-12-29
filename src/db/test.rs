use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread::sleep,
    time::Duration,
};

use serial_test::serial;

use anyhow::Result;
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

use crate::{
    config::Config,
    db::{DbSqlite, DbTrait},
};

use super::MimeDataMap;

fn prepare_db_dir() -> PathBuf {
    let fmt_layer = fmt::layer().with_target(false);
    let filter_layer = EnvFilter::try_from_default_env().unwrap_or(EnvFilter::new(format!(
        "warn,{}=info",
        env!("CARGO_CRATE_NAME")
    )));
    let _ = tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer)
        .try_init();

    let db_dir = PathBuf::from("tests");
    let _ = std::fs::create_dir_all(&db_dir);
    remove_dir_contents(&db_dir);
    db_dir
}

#[tokio::test]
#[serial]
async fn test() -> Result<()> {
    let db_dir = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_dir).await?;

    test_db(&mut db).await.unwrap();

    db.clear().await?;

    test_db(&mut db).await.unwrap();

    Ok(())
}

fn build_content(content: &[(&str, &str)]) -> MimeDataMap {
    content
        .iter()
        .map(|(mime, content)| (mime.to_string(), content.as_bytes().into()))
        .collect()
}

async fn test_db(db: &mut DbSqlite) -> Result<()> {
    assert!(db.len() == 0);

    let data = build_content(&[("text/plain", "content")]);

    db.insert_with_time(data.clone(), 10).await.unwrap();

    assert!(db.len() == 1);

    sleep(Duration::from_millis(1000));

    db.insert_with_time(data.clone(), 20).await.unwrap();

    assert!(db.len() == 1);

    sleep(Duration::from_millis(1000));

    let data2 = build_content(&[("text/plain", "content2")]);

    db.insert_with_time(data2.clone(), 30).await.unwrap();

    assert_eq!(db.len(), 2);

    let next = db.iter().next().unwrap();

    assert!(next.raw_content == data2);

    Ok(())
}

#[tokio::test]
#[serial]
async fn test_delete_old_one() {
    let db_path = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    let data = build_content(&[("text/plain", "content")]);

    db.insert(data).await.unwrap();

    sleep(Duration::from_millis(100));

    let data = build_content(&[("text/plain", "content2")]);

    db.insert(data).await.unwrap();

    assert_eq!(db.len(), 2);

    drop(db);
    let db = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    assert_eq!(db.len(), 2);

    let config = Config {
        maximum_entries_lifetime: Some(0),
        ..Default::default()
    };
    drop(db);
    let db = DbSqlite::with_path(&config, &db_path).await.unwrap();

    assert_eq!(db.len(), 0);
}

#[tokio::test]
#[serial]
async fn same() {
    let db_path = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    let data = build_content(&[("text/plain", "content")]);

    db.insert(data.clone()).await.unwrap();
    db.insert(data.clone()).await.unwrap();
    assert!(db.len() == 1);
}

#[tokio::test]
#[serial]
async fn favorites() {
    let db_path = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    let now1 = 1000;
    let data1 = build_content(&[("text/plain", "content1")]);
    db.insert_with_time(data1, now1).await.unwrap();

    let now2 = 2000;
    let data2 = build_content(&[("text/plain", "content2")]);
    db.insert_with_time(data2, now2).await.unwrap();

    let now3 = 3000;
    let data3 = build_content(&[("text/plain", "content3")]);
    db.insert_with_time(data3.clone(), now3).await.unwrap();

    db.add_favorite(now3, None).await.unwrap();

    assert!(db.get_from_id(now3).unwrap().is_favorite);
    assert_eq!(db.favorites.len(), 1);

    db.delete(now3).await.unwrap();

    assert_eq!(db.favorites.len(), 0);

    db.insert_with_time(data3.clone(), now3).await.unwrap();

    db.add_favorite(now1, None).await.unwrap();

    db.add_favorite(now3, None).await.unwrap();

    db.add_favorite(now2, Some(1)).await.unwrap();

    assert_eq!(db.favorites.len(), 3);

    assert_eq!(db.favorites.fav(), &vec![now1, now2, now3]);

    db.remove_favorite(now2).await.unwrap();

    assert_eq!(db.len(), 3);

    drop(db);
    let db = DbSqlite::with_path(
        &Config {
            maximum_entries_lifetime: Some(0),
            ..Default::default()
        },
        &db_path,
    )
    .await
    .unwrap();

    assert_eq!(db.len(), 2);

    assert_eq!(db.favorites.len(), 2);
    assert_eq!(db.favorites.fav(), &vec![now1, now3]);
}

#[tokio::test]
#[serial]
async fn delete_favorite_then_restart() -> Result<()> {
    let db_path = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;

    for time in [1000, 2000, 3000] {
        let content = time.to_string();
        db.insert_with_time(build_content(&[("text/plain", &content)]), time)
            .await?;
        db.add_favorite(time, None).await?;
    }

    db.delete(1000).await?;
    drop(db);

    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;
    assert_eq!(db.favorites.fav(), &vec![2000, 3000]);

    // A database that already has a gap in the positions opens too, and is repaired.
    sqlx::query("UPDATE FavoriteClipboardEntries SET position = position * 2 + 1")
        .execute(db.connection())
        .await?;
    drop(db);

    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;
    assert_eq!(db.favorites.fav(), &vec![2000, 3000]);

    let positions: Vec<i32> =
        sqlx::query_scalar("SELECT position FROM FavoriteClipboardEntries ORDER BY position")
            .fetch_all(db.connection())
            .await?;
    assert_eq!(positions, vec![0, 1]);

    Ok(())
}

#[tokio::test]
#[serial]
async fn get_follows_search() -> Result<()> {
    let db_path = prepare_db_dir();

    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;

    db.insert_with_time(build_content(&[("text/plain", "apple")]), 1000)
        .await?;
    db.insert_with_time(build_content(&[("text/plain", "banana")]), 2000)
        .await?;

    db.set_query_and_search("apple".into());

    assert_eq!(db.get(0).unwrap().id, 1000);

    db.set_query_and_search("".into());
    db.add_favorite(1000, None).await?;

    assert_eq!(db.latest().unwrap().id, 2000);

    Ok(())
}

#[tokio::test]
#[serial]
async fn database_is_private() -> Result<()> {
    let db_path = prepare_db_dir();
    let db = DbSqlite::with_path(&Config::default(), &db_path).await?;

    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let files = || {
        fs::read_dir(&db_path)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().contains(".sqlite"))
    };

    assert_eq!(mode(&db_path), 0o700);
    files().for_each(|file| assert_eq!(mode(&file), 0o600));

    // A database from an earlier version that others could read.
    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o755))?;
    for file in files() {
        fs::set_permissions(file, fs::Permissions::from_mode(0o644))?;
    }
    drop(db);
    let _db = DbSqlite::with_path(&Config::default(), &db_path).await?;

    assert_eq!(mode(&db_path), 0o700);
    files().for_each(|file| assert_eq!(mode(&file), 0o600));

    Ok(())
}

#[tokio::test]
#[serial]
async fn deleted_text_leaves_the_disk() -> Result<()> {
    let db_path = prepare_db_dir();
    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;

    let on_disk = |text: &str| {
        fs::read_dir(&db_path)
            .unwrap()
            .flatten()
            .filter_map(|e| fs::read(e.path()).ok())
            .any(|bytes| bytes.windows(text.len()).any(|w| w == text.as_bytes()))
    };

    db.insert_with_time(build_content(&[("text/plain", "made-up-secret-1")]), 1000)
        .await?;
    db.insert_with_time(build_content(&[("text/plain", "made-up-secret-2")]), 2000)
        .await?;
    assert!(on_disk("made-up-secret-1"));

    db.delete(1000).await?;
    assert!(!on_disk("made-up-secret-1"));

    db.clear().await?;
    assert!(!on_disk("made-up-secret-2"));

    Ok(())
}

#[tokio::test]
#[serial]
async fn limits_keep_favorites_and_newest() -> Result<()> {
    let db_path = prepare_db_dir();
    let mut db = DbSqlite::with_path(&Config::default(), &db_path).await?;
    let now = crate::utils::now_millis();

    for (age, text) in [
        (4, "old favorite"),
        (3, "older"),
        (2, "newer"),
        (1, "newest"),
    ] {
        db.insert_with_time(build_content(&[("text/plain", text)]), now - age)
            .await?;
    }
    db.add_favorite(now - 4, None).await?;

    let config = Config {
        maximum_entries_number: Some(2),
        ..Default::default()
    };
    db.apply_limits(&config).await?;

    let kept: Vec<_> = db.iter().map(|e| e.id).collect();
    assert_eq!(kept, vec![now - 4, now - 1, now - 2]);

    Ok(())
}

#[tokio::test]
#[serial]
async fn lock() {
    let db_path = prepare_db_dir();

    let mut db1 = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    let mut db2 = DbSqlite::with_path(&Config::default(), &db_path)
        .await
        .unwrap();

    let now1 = 1000;
    let data1 = build_content(&[("text/plain", "content1")]);
    db1.insert_with_time(data1, now1).await.unwrap();

    let now2 = 2000;
    let data2 = build_content(&[("text/plain", "content2")]);
    db1.insert_with_time(data2, now2).await.unwrap();

    let now3 = 3000;
    let data3 = build_content(&[("text/plain", "content3")]);
    db1.insert_with_time(data3.clone(), now3).await.unwrap();

    let now4 = 4000;
    let data4 = build_content(&[("text/plain", "content3")]);
    db2.insert_with_time(data4.clone(), now4).await.unwrap();

    assert_eq!(db1.len(), 3);
    assert_eq!(db2.len(), 0);
}

fn remove_dir_contents(dir: &Path) {
    pub fn inner(dir: &Path) -> Result<(), std::io::Error> {
        for entry in fs::read_dir(dir)?.flatten() {
            let path = entry.path();

            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }

    let _ = inner(dir);
}

use std::time::Instant;

#[tokio::test]
#[ignore = "bench"]
async fn bench_search_from_system_path() {
    let mut db = DbSqlite::new(&Config::default()).await.unwrap();

    let now = Instant::now();

    println!("{}", db.len());

    db.set_query_and_search("a".into());

    println!("Elapsed: {:?}", now.elapsed());
}
