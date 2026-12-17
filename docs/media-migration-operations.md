# Media migration and recovery runbook

This runbook describes the current Jellyfin-to-Ozma import and recovery tools.
The import adopts media in place and marks those files shared; it does not copy
or protect the media bytes. The SQLite index backup also excludes artwork,
provider credentials, and media files. Do not retire the original Jellyfin
library or its storage as part of this procedure.

The automated recovery qualification has passed in a network-isolated,
rootless Podman container with a relocated media root, restored artwork,
production controller startup, named-viewer range delivery, and denial for a
second viewer. That is a same-host software rehearsal. A provider-backed
cutover, a clean-host restore, physical host failure, and client rollback have
not been qualified.

## Before import

1. Choose the exact Ozma accounts and principal scopes for each Jellyfin
   viewer. Confirm library access and metadata fields with the viewer-scoped
   credentials. Keep administrator credentials separate from viewer tokens.
2. Keep the original media roots and Jellyfin database protected by the
   household's normal storage/server backup. The import hashes and references
   the original files; it does not make a second copy. Protect the Ozma user
   database and runtime configuration separately. The media index stores user
   mappings, grants, and progress, but does not contain account authentication
   secrets.
3. Create a private migration manifest. Its top-level keys are exactly
   `version`, `required_metadata_fields`, and `viewers`. A viewer entry has
   `provider_user_id`, `ozma_user_id`, `principal_scope`, `token_env`, and
   `file_roots`. Each file-root entry has `root_id`, `source_root`, and
   `local_root`. `source_root` is the path Jellyfin reports; `local_root` is
   the corresponding path visible to the Ozma host. For example:

   ```json
   {
     "version": 1,
     "required_metadata_fields": ["title", "media_type", "release_year"],
     "viewers": [{
       "provider_user_id": "11111111-1111-4111-8111-111111111111",
       "ozma_user_id": "22222222-2222-4222-8222-222222222222",
       "principal_scope": "household/viewer-a",
       "token_env": "OZMA_MIGRATION_VIEWER_A_TOKEN",
       "file_roots": [{
         "root_id": "movies",
         "source_root": "/srv/jellyfin/movies",
         "local_root": "/srv/jellyfin/movies"
       }]
     }]
   }
   ```

   Store only the name of the token environment variable in the manifest, never
   the token itself. Keep the manifest root-owned or operator-owned with mode
   `0600`; the preflight rejects a public-readable manifest.
4. Configure the environment file with `OZMA_JELLYFIN_URL`,
   `OZMA_JELLYFIN_ADMIN_API_KEY`, `OZMA_JELLYFIN_ADMIN_USER_ID`,
   `OZMA_MEDIA_MIGRATION_MANIFEST`, `OZMA_MEDIA_MIGRATION_INDEX_PATH`, and
   each manifest-named viewer token. Also set `OZMA_USERS_PATH` if the active
   user database is not `controller/users.json`. Keep secrets in a protected
   environment file, not in shell history or command arguments. Run the tools
   through the service manager's `EnvironmentFile` or an operator shell that
   has loaded that protected file; never put secret values on a command line.
5. Set `OZMA_MEDIA_MIGRATION_INDEX_PATH` to a new, private staging index.
   If the controller already has an index, set `OZMA_MEDIA_INDEX_PATH` to its
   absolute path; the staging and production paths must differ. Run:

   ```sh
   python3 scripts/media_migration_preflight.py
   python3 scripts/media_migration_import.py
   ```

   The first command syncs into the isolated staging index and reports viewer,
   access, metadata, artwork, and file-inventory readiness. The second repeats
   the readback checks and prints an import report. Without `--apply`, it does
   not write the production index or modify source files. Stop if either
   command exits nonzero, reports an unmapped viewer/root/item, or says
   `ready_for_cutover` is false. Public service health is not a substitute for
   these scoped checks.

The importer compares prior adopted files with the fresh inventory when a
Jellyfin file move creates a replacement provider item ID. It carries Ozma
resume progress only when viewer scope and stable work identity match, the
adopted-file SHA-256 is identical, and there is one prior candidate. Changed
bytes, another work identity, or multiple possible predecessors leave progress
unmatched for operator review. Jellyfin itself may replace its item ID and
reset provider-side progress on a move; a live 2026-12-15 probe confirmed this
behavior. On Jellyfin 12.0.0, the same isolated live run imported the original
edition and its file hash into a temporary Ozma index for the explicitly
mapped qualification account, saved 8 seconds of viewer progress,
moved the file, and imported the replacement Jellyfin item. Jellyfin had a
new item ID and zero progress; TMDB and IMDb identities and the file SHA-256
were unchanged. Ozma reconciled one predecessor and returned the saved 8
seconds for the replacement edition. Cleanup removed the provider item, source
and destination files, and temporary index, and verified empty viewer/admin
search results and qualification root. Protected evidence is at
`/home/matt/.config/ozma/media-qualification/evidence/jellyfin-migration-move-2026-12-15/report-progress-reconciliation.json`.
Changed bytes, changed work identity, and ambiguous predecessors remain
rejected by regression coverage. This qualifies one mapped viewer and one
same-file move, but a complete live migration with household mappings remains
unqualified. Preserve the source library and do not treat a successful file
rescan as proof that progress survived.

## Applying and protecting the cutover state

Before applying, choose a new absolute path under an existing private
directory for `OZMA_MEDIA_MIGRATION_BACKUP_PATH`; it must not already exist
and must not resolve to either index. Confirm that the index and artwork
filesystems have space and that the existing media storage backup is current. Configure
`OZMA_MEDIA_ARTWORK_ROOT` when the import contains artwork, with a private
directory that is mode `0700` or stricter. Then run:

```sh
python3 scripts/media_migration_import.py --apply
```

The import creates an integrity-checked, mode-`0600` SQLite backup before it
records the migration. It does not back up the media files or the artwork
store. If apply fails after creating the backup, preserve that snapshot and
choose a different new backup path before retrying; the tools never overwrite
existing snapshots. To make a separate verified artwork backup, use a new destination
directory and the index/artwork root configured above:

```sh
python3 scripts/media_migration_artwork_store.py backup \
  "$OZMA_MEDIA_INDEX_PATH" "$OZMA_MEDIA_ARTWORK_ROOT" \
  /protected-backup/ozma-artwork-YYYYMMDD
```

Protect that directory and its manifest with the same access controls as the
index backup. The media backup must be made and verified by the storage system
that owns the media; neither command copies adopted media. Retain the original
Jellyfin database/configuration and original media roots until a separate
rollback and recovery review approves their retirement.

After applying, verify the imported item counts, viewer mappings, grants,
root-relative paths, file hashes, and artwork references from the Ozma
controller. Keep a dated record of the preflight/import JSON reports, index
backup path, artwork backup path, media-storage backup identifier, and the
operator who approved the mapping. Do not place tokens or secret environment
files in that record.

## Restoring on a replacement host

1. Install a reviewed Ozma build and create private destination directories.
   Restore the media bytes from the storage backup first. Keep the relative
   paths unchanged under each restored root. Compare file counts, sizes, and
   SHA-256 values with the backup inventory before starting Ozma.
2. Restore the SQLite snapshot to a new index path. Add one `--root-map` for
   each moved adopted root. For example:

   ```sh
   python3 scripts/media_migration_restore.py \
     /protected-backup/media-index.sqlite \
     /var/lib/ozma/media-index-restored.sqlite \
     --root-map 'household/viewer-a' movies /mnt/media/movies
   ```

   Root rebinding verifies every shared adopted file's size and SHA-256 before
   changing the mapping. The command fails without replacing the original
   snapshot if a file is missing or differs. Repeat `--root-map` for every
   relocated root.
3. Restore artwork against the restored index into a new private directory:

   ```sh
   python3 scripts/media_migration_artwork_store.py restore \
     /var/lib/ozma/media-index-restored.sqlite \
     /protected-backup/ozma-artwork-YYYYMMDD \
     /var/lib/ozma/artwork-restored
   ```

   The restore verifies the indexed artwork inventory and each content hash.
4. Configure the controller to use the restored index, media roots, and
   artwork root. Reauthorize external providers separately: issue fresh
   least-privilege Jellyfin/Seerr credentials, restore the exact viewer-to-Ozma
   account mappings and scopes, and keep the secrets in a protected runtime
   environment file. They are intentionally absent from the SQLite and
   artwork backups. Revoke old tokens only after the replacement instance has
   passed the scoped provider checks.
5. Start the controller and check health, named-viewer login, catalog scope,
   playback offers, an HTTP byte range, artwork reads, and denial for a second
   viewer. Confirm logs and reports contain no credentials or out-of-scope
   paths before opening the service to clients.

The recovery scripts never delete the source snapshot, media backup, or
artwork backup. Keep them until the recovered instance has passed playback,
progress, authorization, and backup checks on the replacement host.

## Rolling clients back to Jellyfin

The import is additive: adopted files remain shared and the original Jellyfin
library is not modified. To roll clients back, point them at the original
Jellyfin server and verify the original library remains readable. Progress
recorded in Ozma after cutover is not automatically written back to Jellyfin.
Export it to a new private file for explicit review and reconciliation:

```sh
python3 scripts/media_migration_export_progress.py \
  "$OZMA_MEDIA_INDEX_PATH" /protected-backup/ozma-progress-YYYYMMDD.json
```

The export contains progress records and states that provider writeback was
not performed. Review the file under the same viewer mapping, reconcile
supported records through Jellyfin's authorized interface, and retain the
export as an audit artifact. Do not import it blindly: provider item identity,
viewer identity, timestamp ordering, and concurrent progress changes need
manual resolution. This manual rollback path has not been rehearsed against a
live Jellyfin server.
