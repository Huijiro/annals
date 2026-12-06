# S3-compatible provider capability matrix

Research for [issue #2, "S3-compatible provider capability matrix"](https://github.com/Huijiro/mcp-docs/issues/2). Checked 2026-12-05.

Everything here comes from vendor documentation or source code. **Nothing was tested against a live bucket.** "Unverified" means the sources checked do not settle the question, not that the feature is missing. Cell labels in brackets link to the source (listed under [Sources](#sources)). For an unverified cell, the link is the page that was checked and is silent.

## Matrix

### Conditional writes

| Provider | PutObject `If-None-Match: *` | PutObject `If-Match` (CAS) | Conditional CompleteMultipartUpload |
|---|---|---|---|
| AWS S3 | Yes [aws-put] | Yes [aws-put] | Yes, both headers [aws-cmu] |
| Cloudflare R2 | Yes, atomic [r2-cond] | Yes, atomic [r2-cond] | Yes, both headers [r2-cond] |
| MinIO (community) | Yes, checked under a namespace lock [minio-precond] [minio-lock] | Yes [minio-precond] [minio-lock] | Yes, both headers [minio-cmuh] [minio-cmu] |
| Garage v2.6.0 | **No** [garage-known]; the handler does not read the header [garage-put] | **No** [garage-put] | **No** [garage-cmu] |
| Backblaze B2 | Unverified: not in the documented headers [b2-put]. A third party reports that the request errors [proxmox] | Unverified [b2-put] | Unverified [b2-cmu] |
| Tigris | Yes [tg-cond] | Yes [tg-cond] | Unverified: not named [tg-cond] [tg-api] |
| Wasabi | Unverified [wb-api] | Unverified [wb-api] | Unverified [wb-api] |
| Hetzner | Unverified; only conditional PUT/DELETE on *versioned* buckets is listed, as unsupported [hz-actions] | Unverified [hz-actions] | Unverified [hz-actions] |
| Ceph RGW | Yes (source) [ceph-put] [ceph-precond] [ceph-atomic] | Yes (source) [ceph-precond] [ceph-atomic] | v20.2.1 and later: yes [ceph-cmu-2021]. v19.2.7: **no**, headers not read [ceph-cmu-1927] |
| Neon Object Storage | Unverified: not listed [neon-s3] | Unverified [neon-s3] | Unverified [neon-s3] |

### Listing and consistency

| Provider | ListObjectsV2 lexicographic order | `start-after` / `continuation-token` | Read-after-write and list-after-write |
|---|---|---|---|
| AWS S3 | Yes for general purpose buckets; **no** for directory buckets [aws-lov2] | Both; no `start-after` on directory buckets [aws-lov2] | Strong, including LIST [aws-cons] |
| Cloudflare R2 | Yes, as stated for the Workers `list` API [r2-workers]; the S3 pages do not say [r2-api] | Both [r2-api] | Strong and global, including LIST (S3 API; caching custom domains relax it) [r2-cons] |
| MinIO | Yes, entries sorted by name [minio-sort] | Both; the token wins over `start-after` [minio-lov2] | Strict, needs a suitable filesystem (xfs, zfs, btrfs) [minio-cons]; `list_quorum` defaults to `strict` [minio-config] |
| Garage | Yes (source: ordered range reads) [garage-list] [garage-table] | Both [garage-list] | Read-after-write only with the default `consistency_mode = "consistent"`; lost in `degraded` and `dangerous` [garage-config]. Listings use the read quorum [garage-table] |
| Backblaze B2 | Yes, "sorted alphabetically by key" [b2-lov2] | `start-after` documented [b2-lov2] | Unverified [b2-s3] |
| Tigris | Unverified [tg-api] | Both pass the vendor's compatibility suite [tg-api] | Strong for Multi-region and Single-region buckets. Global and Dual-region are **eventual across regions** [tg-cons] [tg-cond] |
| Wasabi | Unverified (vendor claims "100% bit-compatible" with S3) [wb-api] | Unverified [wb-api] | "Immediate" / "always consistent" on all operations [wb-cons] [wb-rest] |
| Hetzner | Unverified [hz-actions] | Unverified [hz-actions] | Unverified [hz-overview] |
| Ceph RGW | Ordered by default; unordered only with the non-standard `allow-unordered` [ceph-bucketops] [ceph-index] | Both [ceph-lov2] | Read-after-write guaranteed, ListObjectsV2 included [ceph-index] |
| Neon Object Storage | Unverified [neon-s3] | `continuation-token` listed; **`start-after` not listed** [neon-s3] | Unverified [neon-s3] |

### Versioning, cost and limits

| Provider | Native versioning | Cost, rate and small-object quirks |
|---|---|---|
| AWS S3 | Yes [aws-ver] | us-east-1 Standard: $0.005 per 1,000 PUT/LIST, $0.0004 per 1,000 GET [aws-pricelist]. At least 3,500 writes/s per partitioned prefix [aws-perf]. 128 KB billing minimum on IA classes, not Standard [aws-price] |
| Cloudflare R2 | No (`PutBucketVersioning` unimplemented) [r2-api] | $4.50 per million Class A (includes PUT, LIST), $0.36 per million Class B; a 412 still bills as Class A [r2-price]. **1 write/s per object key**, then 429 [r2-limits] |
| MinIO | Yes [minio-ver] | Self-hosted. Community repository is archived and unmaintained [minio-readme]; AIStor behaviour not checked |
| Garage | No [garage-compat] | Self-hosted, no billing. Missing endpoints return 501, but conditional headers are not an endpoint [garage-compat] [garage-put] |
| Backblaze B2 | Yes, buckets are versioned by default [b2-intro] | No minimum file size or duration [b2-pricing]. PUT and ListObjectsV2 transactions free [b2-trans]. New accounts: 500 upload/download requests per second [b2-rate] |
| Tigris | Only on snapshot-enabled buckets [tg-api] | Standard: $0.005 per 1,000 Class A (includes PUT, LIST), $0.0005 per 1,000 Class B; 412 not charged [tg-price] |
| Wasabi | Yes [wb-ver] | 4 KB minimum billable size [wb-faq]. 90-day minimum storage on pay-as-you-go [wb-faq]; overwritten objects keep billing until it expires [wb-over]. API requests free under a fair-use policy [wb-faq] |
| Hetzner | Yes [hz-general] | **64 kB minimum billable object size**; S3 operations free. 750 requests/s per bucket and per source IP; 50 million objects per bucket [hz-overview] |
| Ceph RGW | Yes [ceph-bucketops] | Self-hosted; operator-configured rate limits [ceph-ratelimit] |
| Neon Object Storage | **No**: configuration is stored but not enforced [neon-s3] | $0.023/GB-month, no per-operation charge [neon-plans]. Throttles with 503 SlowDown, no published number [neon-overview] |

## Per-provider notes

**AWS S3.** The reference behaviour. A failed precondition is 412. Concurrent operations can also return 409, and a concurrent delete can give 404; after a 409 on multipart completion the whole upload has to be restarted [aws-cw].

**Cloudflare R2.** The most explicit guarantees of any provider here. A failed condition on CompleteMultipartUpload aborts the upload. Conditions sent only on CreateMultipartUpload are not re-checked at completion. After a timed-out write, a 404 does not prove the write failed; R2 recommends retrying with `If-None-Match: *` and a unique `x-amz-meta-*` write id [r2-cond] [r2-cons].

**MinIO.** Findings are from community source at commit `7aac2a2` (2026-02-12). `If-Match` on a missing key returns an error and `If-None-Match` proceeds [minio-lock].

**Garage.** Garage calls conditional writes "structurally impossible" because it has no consensus algorithm, and says `if-none-match` cannot be used for mutual exclusion between writers [garage-known]. Inferred from source and not tested: since the PutObject handler ignores the header, a conditional PUT returns success and **overwrites silently** [garage-put]. v3.0.0-beta1 carries the same known issue [garage-known-v3].

**Backblaze B2.** No conditional headers appear on the PutObject, CompleteMultipartUpload or S3 compatibility pages [b2-put] [b2-cmu] [b2-s3]. A July 2025 Proxmox patch (a third-party source, possibly out of date) says B2 fails a PUT that carries `If-None-Match` [proxmox].

**Tigris.** On Global and Dual-region buckets, strong consistency holds only within a region, and Tigris recommends Multi-region or Single-region for conditional writes from several regions [tg-cond]. `If-Match` on a missing destination returns 404 `NoSuchKey` [tg-rename].

**Wasabi.** The S3 API reference describes only differences from AWS and claims full compatibility [wb-api]. No Wasabi page found mentions conditional writes, so do not read that claim as support.

**Hetzner.** Runs on Ceph [hz-overview], but the release is not stated on the pages checked, so the Ceph results cannot be carried over. In particular, a pre-v20.2.1 cluster would not honour conditional multipart completion.

**Ceph RGW.** The PutObject documentation does not list the conditional headers [ceph-objops]; support is read from v21.2.0 source. Create-only is enforced by an exclusive RADOS create, and ETag CAS by comparing the head object's tag [ceph-atomic]. Inferred, not tested: a lost `If-Match` race may surface as an error other than 412 [ceph-race]. Tentacle release notes include fixes to conditional writes (for example on versioning-suspended buckets), so older releases may have edge cases [ceph-relnotes].

**Neon.** Neon **does** offer object storage: "Neon Object Storage", an S3 subset that branches with the database [neon-overview]. Path-style addressing only, one region per project, 10 GiB maximum multipart object [neon-s3] [neon-overview]. Conditional writes and consistency are not documented, versioning is not enforced, and `start-after` is not in the supported ListObjectsV2 parameters [neon-s3].

## Which providers cannot do compare-and-swap

| Status | Providers |
|---|---|
| **Cannot** | Garage (any conditional write) |
| **Partial** | Ceph RGW before v20.2.1: PutObject conditionals in v19.2.7, none on multipart completion. Tigris: PutObject yes, multipart unverified, cross-region caveat on Global and Dual-region buckets |
| **Unverified: treat as no until a probe passes** | Backblaze B2, Wasabi, Hetzner, Neon |
| **Supported** | AWS S3, Cloudflare R2, MinIO, Ceph RGW v20.2.1 and later (from source) |

## Recommended fallback without compare-and-swap

This is a recommendation for the design tickets, not a decision.

1. **Do not use a lock object.** Acquiring one safely needs create-only writes, which is the missing feature. A read-then-write or write-then-list lock is advisory and races; Garage says as much for mutual exclusion [garage-known].
2. **Assume a single writer per Store**, and say so to the user. Make the layout unable to lose data if that assumption breaks: unique Revision keys, and a separate Change Log stream per writer (`changes/<writer-id>/<seq>`) so two writers never write the same key. Each entry records its parent Revision, so concurrent edits show up as two children of one parent that the reader reports.
3. **Detect support when a Store is configured.** On a probe key: create it; create again with `If-None-Match: *` (expect 412); overwrite with a stale `If-Match` (expect 412); overwrite with the current ETag (expect success). A 200 on either rejection step (silently ignored) or an unsupported-header error means no CAS. A sequential probe catches ignored headers but cannot prove atomicity under concurrency, or Tigris cross-region behaviour.

## Implications for the Change Log and concurrency design

- Prefer **create-only entry objects** (`If-None-Match: *` on a zero-padded sequence key) over a mutable head object guarded by `If-Match`. This needs the weaker primitive and avoids R2's 1 write/s per key limit [r2-limits].
- Dense sequence keys let a reader tail the log by GET of `seq + 1`, so it does not depend on `start-after` (not listed by Neon [neon-s3]). With time-based keys and a `start-after` cursor, a late write with a lower key would be skipped.
- Keep every write a single PutObject. Documents are small Markdown, and this avoids the multipart gaps in Ceph, Tigris and others.
- Treat 412, 409 and 404 on a conditional write as a lost race or ambiguous result, then re-read. Tag writes with a unique metadata id so a retry can recognise its own object [r2-cond].
- Small-object billing minimums matter on Hetzner (64 kB) [hz-overview] and Wasabi (4 KB plus 90-day retention) [wb-faq].

## Sources

All accessed 2026-12-05. Source links are pinned to a commit or release tag.

### AWS S3
- aws-cw: https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html
- aws-put: https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutObject.html
- aws-cmu: https://docs.aws.amazon.com/AmazonS3/latest/API/API_CompleteMultipartUpload.html
- aws-lov2: https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html
- aws-cons: https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel
- aws-ver: https://docs.aws.amazon.com/AmazonS3/latest/userguide/Versioning.html
- aws-perf: https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html
- aws-price: https://aws.amazon.com/s3/pricing/
- aws-pricelist: https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonS3/current/us-east-1/index.json (published 2026-11-29)

### Cloudflare R2
- r2-cond: https://developers.cloudflare.com/r2/api/s3/conditional-operations/
- r2-api: https://developers.cloudflare.com/r2/api/s3/api/
- r2-cons: https://developers.cloudflare.com/r2/reference/consistency/
- r2-workers: https://developers.cloudflare.com/r2/api/workers/workers-api-reference/
- r2-price: https://developers.cloudflare.com/r2/pricing/
- r2-limits: https://developers.cloudflare.com/r2/platform/limits/

### MinIO
- minio-readme: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/README.md
- minio-precond: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/object-handlers-common.go#L140-L350
- minio-lock: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-object.go#L1261-L1290
- minio-cmuh: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/object-multipart-handlers.go#L1022-L1033
- minio-cmu: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-multipart.go#L1101-L1125
- minio-sort: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/metacache-entries.go#L310-L323
- minio-lov2: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-server-pool.go#L1372-L1390
- minio-cons: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/distributed/README.md#consistency-guarantees
- minio-config: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/config/README.md
- minio-ver: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/bucket/versioning/README.md

### Garage
- garage-known: https://garagehq.deuxfleurs.fr/documentation/reference-manual/known-issues/
- garage-known-v3: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v3.0.0-beta1/doc/book/reference-manual/known-issues.md
- garage-compat: https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/
- garage-config: https://garagehq.deuxfleurs.fr/documentation/reference-manual/configuration/#consistency_mode
- garage-put: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/put.rs#L58
- garage-cmu: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/multipart.rs#L290
- garage-list: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/list.rs#L635
- garage-table: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/table/table.rs#L480

### Backblaze B2
- b2-s3: https://www.backblaze.com/docs/cloud-storage-s3-compatible-api
- b2-intro: https://www.backblaze.com/apidocs/introduction-to-the-s3-compatible-api
- b2-put: https://www.backblaze.com/apidocs/s3-put-object
- b2-cmu: https://www.backblaze.com/apidocs/s3-complete-multipart-upload
- b2-lov2: https://www.backblaze.com/apidocs/s3-list-objects-v2
- b2-pricing: https://www.backblaze.com/cloud-storage/pricing
- b2-trans: https://www.backblaze.com/cloud-storage/transaction-pricing
- b2-rate: https://www.backblaze.com/docs/cloud-storage-rate-limits
- proxmox (third party): https://lists.proxmox.com/pipermail/pbs-devel/2025-July/014234.html

### Tigris
- tg-cond: https://www.tigrisdata.com/docs/objects/conditionals/
- tg-cons: https://www.tigrisdata.com/docs/concepts/consistency/
- tg-api: https://www.tigrisdata.com/docs/api/s3/
- tg-rename: https://www.tigrisdata.com/docs/objects/object-rename/
- tg-price: https://www.tigrisdata.com/pricing/

### Wasabi
- wb-api: https://docs.wasabi.com/apidocs/wasabi-api
- wb-rest: https://docs.wasabi.com/apidocs/rest-api-introduction
- wb-cons: https://docs.wasabi.com/docs/buckets-and-objects
- wb-ver: https://docs.wasabi.com/docs/versioning
- wb-over: https://docs.wasabi.com/docs/billing-for-overwrites-and-deleted-storage
- wb-faq: https://wasabi.com/pricing/faq

### Hetzner
- hz-actions: https://docs.hetzner.com/storage/object-storage/supported-actions/
- hz-overview: https://docs.hetzner.com/storage/object-storage/overview/
- hz-general: https://docs.hetzner.com/storage/object-storage/faq/general/

### Ceph RGW
- ceph-put: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/rgw_rest_s3.cc#L2906-L2907
- ceph-precond: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L7664-L7733
- ceph-atomic: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L7735-L7785
- ceph-race: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L3628-L3673
- ceph-cmu-2021: https://github.com/ceph/ceph/blob/v20.2.1/src/rgw/driver/rados/rgw_sal_rados.cc#L4327
- ceph-cmu-1927: https://github.com/ceph/ceph/blob/v19.2.7/src/rgw/driver/rados/rgw_sal_rados.cc#L3437
- ceph-lov2: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/rgw_rest_s3.cc#L1943-L1944
- ceph-index: https://github.com/ceph/ceph/blob/v21.2.0/doc/dev/radosgw/bucket_index.rst
- ceph-objops: https://docs.ceph.com/en/latest/radosgw/s3/objectops/
- ceph-bucketops: https://docs.ceph.com/en/latest/radosgw/s3/bucketops/
- ceph-ratelimit: https://docs.ceph.com/en/latest/radosgw/admin/#rate-limit-management
- ceph-relnotes: https://docs.ceph.com/en/latest/releases/tentacle/

### Neon
- neon-overview: https://neon.com/docs/storage/overview
- neon-s3: https://neon.com/docs/storage/s3-compatibility
- neon-plans: https://neon.com/pricing.md

[aws-cw]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html
[aws-put]: https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutObject.html
[aws-cmu]: https://docs.aws.amazon.com/AmazonS3/latest/API/API_CompleteMultipartUpload.html
[aws-lov2]: https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html
[aws-cons]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel
[aws-ver]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/Versioning.html
[aws-perf]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html
[aws-price]: https://aws.amazon.com/s3/pricing/
[aws-pricelist]: https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonS3/current/us-east-1/index.json
[r2-cond]: https://developers.cloudflare.com/r2/api/s3/conditional-operations/
[r2-api]: https://developers.cloudflare.com/r2/api/s3/api/
[r2-cons]: https://developers.cloudflare.com/r2/reference/consistency/
[r2-workers]: https://developers.cloudflare.com/r2/api/workers/workers-api-reference/
[r2-price]: https://developers.cloudflare.com/r2/pricing/
[r2-limits]: https://developers.cloudflare.com/r2/platform/limits/
[minio-readme]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/README.md
[minio-precond]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/object-handlers-common.go#L140-L350
[minio-lock]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-object.go#L1261-L1290
[minio-cmuh]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/object-multipart-handlers.go#L1022-L1033
[minio-cmu]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-multipart.go#L1101-L1125
[minio-sort]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/metacache-entries.go#L310-L323
[minio-lov2]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/cmd/erasure-server-pool.go#L1372-L1390
[minio-cons]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/distributed/README.md#consistency-guarantees
[minio-config]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/config/README.md
[minio-ver]: https://github.com/minio/minio/blob/7aac2a2c5b7c882e68c1ce017d8256be2feea27f/docs/bucket/versioning/README.md
[garage-known]: https://garagehq.deuxfleurs.fr/documentation/reference-manual/known-issues/
[garage-known-v3]: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v3.0.0-beta1/doc/book/reference-manual/known-issues.md
[garage-compat]: https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/
[garage-config]: https://garagehq.deuxfleurs.fr/documentation/reference-manual/configuration/#consistency_mode
[garage-put]: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/put.rs#L58
[garage-cmu]: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/multipart.rs#L290
[garage-list]: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/api/s3/list.rs#L635
[garage-table]: https://git.deuxfleurs.fr/Deuxfleurs/garage/src/tag/v2.6.0/src/table/table.rs#L480
[b2-s3]: https://www.backblaze.com/docs/cloud-storage-s3-compatible-api
[b2-intro]: https://www.backblaze.com/apidocs/introduction-to-the-s3-compatible-api
[b2-put]: https://www.backblaze.com/apidocs/s3-put-object
[b2-cmu]: https://www.backblaze.com/apidocs/s3-complete-multipart-upload
[b2-lov2]: https://www.backblaze.com/apidocs/s3-list-objects-v2
[b2-pricing]: https://www.backblaze.com/cloud-storage/pricing
[b2-trans]: https://www.backblaze.com/cloud-storage/transaction-pricing
[b2-rate]: https://www.backblaze.com/docs/cloud-storage-rate-limits
[proxmox]: https://lists.proxmox.com/pipermail/pbs-devel/2025-July/014234.html
[tg-cond]: https://www.tigrisdata.com/docs/objects/conditionals/
[tg-cons]: https://www.tigrisdata.com/docs/concepts/consistency/
[tg-api]: https://www.tigrisdata.com/docs/api/s3/
[tg-rename]: https://www.tigrisdata.com/docs/objects/object-rename/
[tg-price]: https://www.tigrisdata.com/pricing/
[wb-api]: https://docs.wasabi.com/apidocs/wasabi-api
[wb-rest]: https://docs.wasabi.com/apidocs/rest-api-introduction
[wb-cons]: https://docs.wasabi.com/docs/buckets-and-objects
[wb-ver]: https://docs.wasabi.com/docs/versioning
[wb-over]: https://docs.wasabi.com/docs/billing-for-overwrites-and-deleted-storage
[wb-faq]: https://wasabi.com/pricing/faq
[hz-actions]: https://docs.hetzner.com/storage/object-storage/supported-actions/
[hz-overview]: https://docs.hetzner.com/storage/object-storage/overview/
[hz-general]: https://docs.hetzner.com/storage/object-storage/faq/general/
[ceph-put]: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/rgw_rest_s3.cc#L2906-L2907
[ceph-precond]: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L7664-L7733
[ceph-atomic]: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L7735-L7785
[ceph-race]: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/driver/rados/rgw_rados.cc#L3628-L3673
[ceph-cmu-2021]: https://github.com/ceph/ceph/blob/v20.2.1/src/rgw/driver/rados/rgw_sal_rados.cc#L4327
[ceph-cmu-1927]: https://github.com/ceph/ceph/blob/v19.2.7/src/rgw/driver/rados/rgw_sal_rados.cc#L3437
[ceph-lov2]: https://github.com/ceph/ceph/blob/v21.2.0/src/rgw/rgw_rest_s3.cc#L1943-L1944
[ceph-index]: https://github.com/ceph/ceph/blob/v21.2.0/doc/dev/radosgw/bucket_index.rst
[ceph-objops]: https://docs.ceph.com/en/latest/radosgw/s3/objectops/
[ceph-bucketops]: https://docs.ceph.com/en/latest/radosgw/s3/bucketops/
[ceph-ratelimit]: https://docs.ceph.com/en/latest/radosgw/admin/#rate-limit-management
[ceph-relnotes]: https://docs.ceph.com/en/latest/releases/tentacle/
[neon-overview]: https://neon.com/docs/storage/overview
[neon-s3]: https://neon.com/docs/storage/s3-compatibility
[neon-plans]: https://neon.com/pricing.md
