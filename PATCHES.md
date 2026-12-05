# Local patches on top of upstream tower-http

Branch `fsrs` is upstream main plus the merged open PRs #774, #773, #757, #759, #755 and
#761 (http-range-header 1.x), plus the changes below. All are in
`tower-http/src/services/fs/serve_dir/`.

1. `Metadata::etag()` and `Metadata::last_modified()` hooks (`backend.rs`, `open_file.rs`
   `validators`). Defaults reproduce the upstream values (ETag from size + mtime, mtime as
   Last-Modified). A backend can supply a stronger validator (file_server_rs includes the NTFS
   ChangeTime). The If-Match, If-None-Match and If-Range checks use it, and the 200, 206, 304
   and 416 responses carry it. RFC 9110 section 8.8.2, 8.8.3.
2. `LastModified::from_system_time` (`headers.rs`) returns `None` for times before 1970 or from
   year 10000 on; `HttpDate::from` panics on them. A missing Last-Modified is skipped by the
   date preconditions. RFC 9110 section 5.6.7 (HTTP-date has a four-digit year), 13.1.3, 13.1.4.
3. `If-Match: *` and `If-None-Match: *` depend on the file existing, not on having an ETag
   (`headers.rs` `precondition_passes`, `open_file.rs` `Preconditions::check`). The file is open,
   so `*` is true for If-Match and false for If-None-Match. A list never matches a missing ETag.
   RFC 9110 section 13.1.1, 13.1.2.
4. Range applies to GET only (`open_file.rs` `honored_range`): HEAD and other methods ignore
   it. RFC 9110 section 14.2.
5. `If-Range` holds only for a single strong ETag equal to the current one (`headers.rs`
   `IfRange`). An HTTP-date never matches, even if equal to Last-Modified, and several
   `If-Range` fields never match. Reason: Last-Modified has one-second resolution and the ETag
   can include a change counter that moves while the date stays the same, so the date is not a
   strong validator. RFC 9110 section 13.1.5 (a date is only usable when it is a strong
   validator).
6. `If-Modified-Since` and `If-Unmodified-Since` are used only when exactly one field is present
   and it is a valid HTTP-date (`headers.rs` `single_http_date`). Several fields or a
   comma-joined value are ignored instead of taking the first field. RFC 9110 section 13.1.3,
   13.1.4 ("MUST ignore ... if the field value is not a valid HTTP-date" or has more than one
   member).
7. A single suffix-range with a non-zero length on an empty file is answered 200 with the empty
   body (`open_file.rs` `try_parse_range`). It is satisfiable, but a 206 cannot be written in
   Content-Range for zero bytes. `bytes=0-0`, `bytes=0-` and `bytes=-0` stay 416.
   RFC 9110 section 14.1.1 ("the only satisfiable form of range-spec in a GET request is a
   suffix-range with a non-zero suffix-length").

8. HEAD rechecks the type of the metadata it answers from (`open_file.rs`). `ServeDir` classifies
   the path with one lookup and HEAD reads metadata again; if the path became a directory in
   between, HEAD now answers not-found (fallback or 404) instead of a file response with the
   directory's validators and length (test `head_of_a_path_that_became_a_directory_is_not_a_file_response`).
   GET does the same when the file it opened reports a directory, instead of failing on the first
   read (test `get_of_a_path_that_became_a_directory_is_not_found`).

Not patched, covered by upstream PRs: units case-insensitive and unknown units ignored (#755),
http-range-header 1.x, empty-file ranges and multi-range `.len()` (#761). Multi-range requests
are decided before validation in `try_parse_range`, so spellings such as `bytes=00-01,04-05`
and `bytes=0-1,4-5` get the same answer (test `multi_range_answer_does_not_depend_on_spelling`).
