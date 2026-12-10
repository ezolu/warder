//! What ingest relies on, and no page can show: the keys held in memory, and ids used once.

use std::path::Path;

use rusqlite::Transaction;

use super::{Project, Projects};
use crate::{
    ManualClock,
    people::Organisation,
    storage::{self, Storage},
};

async fn open(data_dir: &Path) -> (Storage, Projects) {
    let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap()).clock();
    let storage = Storage::open(data_dir, &clock).unwrap();
    let projects = Projects::load(storage.clone(), clock).await.unwrap();
    (storage, projects)
}

async fn add_organisation(storage: &Storage) -> Organisation {
    let add = |transaction: &Transaction<'_>| {
        let sql = "INSERT INTO organisations (name, created_at) VALUES ('Acme', 0)";
        transaction.execute(sql, [])?;
        let sql = "SELECT id, public_id FROM organisations WHERE id = last_insert_rowid()";
        let added = transaction.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok::<_, storage::Error>(added)
    };
    let (id, public_id) = storage.write(add).await.unwrap();
    Organisation {
        requires_2fa: false,
        id,
        public_id,
        name: "Acme".to_owned(),
    }
}

async fn create(projects: &Projects, organisation: &Organisation) -> Project {
    let Ok(id) = projects.create(organisation, "Checkout").await else {
        panic!("the name is good")
    };
    let all = projects.all(organisation).await.unwrap();
    all.into_iter().find(|project| project.id == id).unwrap()
}

/// The id and the text of the newest key.
async fn newest_key(projects: &Projects, project: &Project) -> (i64, String) {
    let key = projects.keys(project).await.unwrap().remove(0);
    (key.id, key.public_key)
}

#[tokio::test]
async fn a_key_is_known_from_memory_until_it_is_rotated_or_revoked() {
    let data_dir = tempfile::tempdir().unwrap();
    let (storage, projects) = open(data_dir.path()).await;
    add_organisation(&storage).await;
    let acme = add_organisation(&storage).await;
    let (one, other) = (
        create(&projects, &acme).await,
        create(&projects, &acme).await,
    );
    let (first_id, first) = newest_key(&projects, &one).await;
    let (_, others) = newest_key(&projects, &other).await;

    assert_eq!(projects.organisation_of_key(one.id, &first), Some(acme.id));
    assert_eq!(projects.organisation_of_key(one.id, &others), None);
    assert_eq!(projects.organisation_of_key(99, &first), None);

    projects.rotate_key(&one, first_id).await.unwrap();
    let (second_id, second) = newest_key(&projects, &one).await;
    assert_eq!(projects.organisation_of_key(one.id, &first), None);
    assert_eq!(projects.organisation_of_key(one.id, &second), Some(acme.id));

    // The same after a restart.
    storage.close().await;
    let (_storage, projects) = open(data_dir.path()).await;
    assert_eq!(projects.organisation_of_key(one.id, &first), None);
    assert_eq!(projects.organisation_of_key(one.id, &second), Some(acme.id));

    projects.revoke_key(&one, second_id).await.unwrap();
    assert_eq!(projects.organisation_of_key(one.id, &second), None);
    projects.create_key(&one).await.unwrap();
    let (_, third) = newest_key(&projects, &one).await;
    assert_eq!(projects.organisation_of_key(one.id, &second), None);
    assert_eq!(projects.organisation_of_key(one.id, &third), Some(acme.id));
    assert_eq!(
        projects.organisation_of_key(other.id, &others),
        Some(acme.id)
    );
}

#[tokio::test]
async fn a_key_is_gone_from_memory_even_if_whoever_revoked_it_did_not_wait() {
    let data_dir = tempfile::tempdir().unwrap();
    let (storage, projects) = open(data_dir.path()).await;
    let acme = add_organisation(&storage).await;
    let project = create(&projects, &acme).await;
    let (id, key) = newest_key(&projects, &project).await;

    // As when a browser closes the connection: it is queued, and nobody waits for the answer.
    tokio::select! {
        biased;
        _ = projects.revoke_key(&project, id) => {}
        () = async {} => {}
    }
    storage
        .write(|_| Ok::<_, storage::Error>(()))
        .await
        .unwrap();

    assert_eq!(projects.organisation_of_key(project.id, &key), None);
}

#[tokio::test]
async fn the_id_of_a_project_is_never_used_again() {
    let data_dir = tempfile::tempdir().unwrap();
    let (storage, projects) = open(data_dir.path()).await;
    let acme = add_organisation(&storage).await;
    create(&projects, &acme).await;
    let last = create(&projects, &acme).await;
    let remove = |transaction: &Transaction<'_>| {
        transaction.execute_batch("DELETE FROM project_keys; DELETE FROM projects")?;
        Ok::<_, storage::Error>(())
    };
    storage.write(remove).await.unwrap();
    storage.close().await;

    let (_storage, projects) = open(data_dir.path()).await;
    assert!(create(&projects, &acme).await.id > last.id);
}

#[tokio::test]
async fn an_organisation_sees_only_its_own_projects() {
    let data_dir = tempfile::tempdir().unwrap();
    let (storage, projects) = open(data_dir.path()).await;
    let acme = add_organisation(&storage).await;
    let other = add_organisation(&storage).await;
    let project = create(&projects, &acme).await;
    assert_eq!(projects.all(&acme).await.unwrap(), [project]);
    assert_eq!(projects.all(&other).await.unwrap(), []);
}
