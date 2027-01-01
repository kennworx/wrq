//! A prune approval binds a host and policy to the exact images shown at preview time.
//! Each file is published once. Image and name positions preserve the reviewed order.

use super::{AdoptionPreview, PreviewImage};
use rusqlite::params;
use std::{io, path::Path};

impl AdoptionPreview {
    /// Save a new approval without replacing a previous decision.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        crate::snapshot_db::publish_noclobber(path, |db| {
            db.execute_batch(
                "CREATE TABLE policy(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    host TEXT, min_age_s INTEGER NOT NULL, dangling INTEGER NOT NULL CHECK(dangling IN (0,1)),
                    image_count INTEGER NOT NULL) STRICT;
                 CREATE TABLE images(position INTEGER PRIMARY KEY, id TEXT NOT NULL, name_count INTEGER NOT NULL) STRICT;
                 CREATE TABLE names(image INTEGER NOT NULL REFERENCES images(position),
                    position INTEGER NOT NULL, name TEXT NOT NULL, PRIMARY KEY(image, position)) STRICT;",
            )?;
            db.execute(
                "INSERT INTO policy VALUES(1,?1,?2,?3,?4)",
                params![
                    self.host,
                    self.min_age_s.cast_signed(),
                    self.dangling,
                    self.images.len()
                ],
            )?;
            let mut images = db.prepare("INSERT INTO images VALUES(?1,?2,?3)")?;
            let mut names = db.prepare("INSERT INTO names VALUES(?1,?2,?3)")?;
            for (position, image) in self.images.iter().enumerate() {
                images.execute(params![position, image.id, image.names.len()])?;
                for (idx, name) in image.names.iter().enumerate() {
                    names.execute(params![position, idx, name])?;
                }
            }
            Ok(())
        })
    }

    /// Read a complete approval; a partial inventory cannot authorize pruning.
    pub fn load(path: &Path) -> io::Result<Self> {
        crate::snapshot_db::load(path, |db| {
            let (host, age, dangling, count) = db.query_row(
                "SELECT host,min_age_s,dangling,image_count FROM policy WHERE singleton=1",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)?,
                        r.get(2)?,
                        r.get::<_, usize>(3)?,
                    ))
                },
            )?;
            let mut images =
                db.prepare("SELECT position,id,name_count FROM images ORDER BY position")?;
            let mut names =
                db.prepare("SELECT name FROM names WHERE image=?1 ORDER BY position")?;
            let images = images
                .query_map([], |r| {
                    let names = names
                        .query_map([r.get::<_, usize>(0)?], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?;
                    if names.len() != r.get::<_, usize>(2)? {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    Ok(PreviewImage {
                        id: r.get(1)?,
                        names,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if images.len() != count {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(Self {
                host,
                min_age_s: age.cast_unsigned(),
                dangling,
                images,
            })
        })
    }
}
