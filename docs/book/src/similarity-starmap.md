# Similarity and Starmap

Similarity tools help you move by sound instead of only by folder name, filename, or tag.

## Automatic Similarity Processing

Yield prepares all your sources for similarity in the background, starting with the open one. You do not need to open a source for this. It picks up new and changed files after each scan, and continues where it stopped the next time you start Yield. A source that is unavailable, such as a disconnected drive, is tried again later.

The sample list shows the progress:

- **Grey name:** the file was found but is not prepared yet.
- **Normal name:** the file is ready for similarity search.
- **Normal name with `!`:** the file cannot be prepared. Hover over the mark to see why.

While files are outstanding, the source shows a count such as `3,200 / 5,223`. Similarity currently supports WAV files up to 256 MB.

## Similarity Search

Click the circle at the far left of a sample to find sounds like it. That sample moves to the top of the browser as the reference, and the others follow below it, most similar first. The same action is in the sample's context menu as **Similarity search**.

- The search compares every prepared sample in the source, not only the visible rows. Samples that are not prepared are left out.
- Folder scope, search text, tags, ratings, collections, playback type, and Harvest filters narrow the results. The reference sample always stays at the top.
- If the reference sample is still grey, the browser says so and shows the results as soon as it is ready.
- Column headers do not sort the list during a search.
- Click the filled circle again, or **✕** above the list, to return to the ordinary list. Click another sample's circle to search from that sample instead.

## Similarity Aspects

During a search, the **Similarity** column shows one vertical bar per aspect. A full bar means the two samples match completely in that aspect, and an empty bar means they have nothing in common. Hover over the bars for percentages.

- **Overall:** every measured property together.
- **Spectrum:** broad frequency shape.
- **Timbre:** tone color.
- **Pitch:** tonal center, estimated from the spectrum.
- **Amp:** amplitude and envelope.

The strip above the list shows the color of each aspect and sets the ranking. Click an aspect to include or exclude it, and use **−** and **+** to change its weight. The list is ranked by the weighted average of the included aspects. For example, keep only Timbre when looking for a similar color, or only Amp when envelope shape matters more.

## Starmap

Starmap shows the current scoped result set as a spatial similarity view.

- The Starmap button switches between row list and map view.
- The search field filters the same scoped results shown in the map.
- Zoom controls change map scale.
- The target button focuses the selected node.
- The reset button returns the map viewport to its default framing.
- `F` focuses the selected Starmap node.

Each point represents a listed sample. Nearby points are more related than distant points within the current Starmap layout.

## Starmap Auditioning

Use Starmap when you want to scan related sounds as clusters.

- Click a point to select and audition the sample.
- Drag through points to audition nearby sounds quickly.
- Use the list toggle to return to rows without losing source, folder, search, or filter context.

The status line shows how many current results have Starmap positions. If the count is lower than the listed total, process the source and wait for analysis to finish.
