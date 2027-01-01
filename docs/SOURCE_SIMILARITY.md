# Source similarity search

A search ranks every prepared sample of one source against a reference sample,
inside the browser list. The user guide describes it in
[Similarity and Starmap](book/src/similarity-starmap.md).

## Catalog

`CatalogCommand::RequestSimilarity` carries the source, lifecycle, revision,
anchor path and manifest length. The catalog worker reads the verified
`features-v1` vectors with `SourceWriter::visit_feature_vectors`, one at a time,
and returns five raw cosines per manifest entry in manifest order.

- The read is database-only. It opens no audio, queues no work and does not renew
  the source lease.
- A sample without a verified vector has no scores. It never fails the search.
- An anchor without a vector fails with `AnchorUnavailable`. A different revision
  or manifest length fails with `StaleSource`, because scores are positional.
- The result is charged to the shared tag-read budget by manifest length.
- The read does not take the source's attempt slot. It therefore neither cancels
  other work on the source nor is dropped when other work starts.

## Browser

`similarity_list.rs` owns the search. `BrowserViewModel::set_similarity` applies
it to the rows, so selection, keyboard navigation, dragging and filters all follow
the displayed order.

- The search repeats when the revision, the anchor's preparation, or the source's
  overall preparation changes, and when an answer does not arrive.
- A ranking survives metadata changes. It is dropped when the list of files
  changes, until the repeated search answers.
- Bars and ranking use the angle between descriptors instead of the raw cosine:
  `1 - acos(cosine) / 90°`. Both ends and the order within one aspect are the same,
  but near matches remain distinguishable. In a 5,207-sample library the median
  unrelated pair had a raw spectrum cosine of 0.82.
- Aspect choices and weights are kept for the session and only reorder existing
  scores.
- Pitch is the existing spectrum-based proxy, not a pitch detector.
