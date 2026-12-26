# Ozma TV Home: what did the viewer come here to do?

**Design objective:** help someone spend their attention as they intended. A successful visit might be a three-hour film, ten minutes exploring, switching straight to the console, checking a timer, or leaving. A good test question afterwards is **“Would you choose to spend that time the same way again?”**

![Firefox preview: Lounge, Discover, Studio and favourites only](tv-home-preview.jpg)

## Evidence from the screens

Reviewed saved Hisense VIDAA Home and Moonfin screens, Ozma native timer, Mix room and browser captures, plus Alvidaa's [launcher examples](https://github.com/carteakey/alvidaa/tree/main/docs/launcher) including ArcGlass home, sources and all-apps. The Apple TV-labelled photograph in that collection is a layout reference; its label doesn't establish that it runs tvOS. No new TV captures. Still images establish layout; motion timings below are prototype choices.

| Screen | Experience | Decision for Ozma |
|---|---|---|
| VIDAA Home | In the saved Home view the first yellow outline is on Learn More for a promotion. Moonfin is below, beside editorial picks. The familiar app strip is a useful escape route. | Start on a chosen activity. Give existing apps, external inputs and stock Home a visible row. Re-resolve app keys through the host each time: the stale Moonfin Recent URL previously opened a blank screen. |
| Moonfin | A full-bleed backdrop makes choosing a film feel inviting. Small glass controls and synopsis compete with detailed artwork. | One large name and useful next step on a shaded background. Keep artwork stable while the viewer crosses a row. |
| ArcGlass and DirectFB dock | A short dock leaves the wallpaper visible. Sources exposes signal state before switching. A highlighted card visibly separates from neighbours. | Offer a quiet home and distinct focus ring. A future input binding should show confirmed signal separately from availability. |
| Ozma | Timer has a legible primary task. Mix room has useful live information. The catalogue demo dedicates space to install flags; native local pages cycle linearly. | Bring the active task into the room view. Keep engineering details behind diagnostics. Preserve row position when moving vertically. |

## Research: three different questions

**What do I value? What do I want now? What happened because the interface made it the default?** Keep those signals separate.

1. [Netflix engineering, 2012](https://netflixtechblog.com/netflix-recommendations-beyond-the-5-stars-part-1-55838468f429) explains why the final Netflix Prize ensemble's added accuracy did not justify deployment. [Gomez-Uribe & Hunt, 2015, §§2, 2.4, 4](https://doi.org/10.1145/2843948) describe moving beyond star prediction to visits, exposures, plays and context. Their estimate of 60–90 seconds, 10–20 titles and perhaps three inspected closely is historical Netflix consumer research, not a universal attention limit. Their Continue Watching algorithm considered where someone stopped, elapsed time and intervening viewing. Their commercial outcomes included retention and hours streamed. Ozma can borrow the method and choose a different success measure.
2. [Milkman, Rogers & Bazerman, 2009](https://doi.org/10.1287/mnsc.1080.0994) analysed Australian Quickflix data: 4,474 subscribers and 101,545 DVD rentals over four months. For the same person, more aspirational films stayed out longer. The estimated probability of reversing the queue order rose about 1.3 percentage points from a 12% baseline when the more aspirational title came first. Returns proxy viewing; the study did not observe watching. Preserve long-term interests in Saved, while allowing Tonight to differ. Avoid assigning moral labels to genres.
3. [Netflix artwork experiments, 2017](https://netflixtechblog.com/artwork-personalization-c589f074ad76) explain how the same title can attract different viewers with different presentations. A click partly measures the image and placement. Compare impressions under similar exposure, keep titles recognizable and distinguish a preview from a confirmed play.
4. [Anderson et al., 1986](https://pubmed.ncbi.nlm.nih.gov/3757598/) observed 4,672 hours in 99 families with young children. Rooms were empty for 14.7% of TV-on time. Time with TV and percentage visual attention were not significantly correlated. Historical family sample; do not generalize the percentage. Background listening can be the intended use. No camera or microphone is needed for this design.
5. [Don’t Let Netflix Drive the Bus, 2023](https://doi.org/10.1145/3579604) interviewed 20 regular users about mood, convenience and agency. [Randomized autoplay study, 2025, Table 6](https://doi.org/10.1145/3710928): 76 US moderate-to-heavy users, 38 per arm. Disabling autoplay reduced estimated session length by 17.6 minutes and daily playback by 21 minutes relative to controls. Both groups increased daily playback over baseline. 62% expressed reluctance about automatic continuation despite having it enabled; about half the intervention group intended to turn it back on. Logs measure playback, interviews describe motives. Offer session-level continuation controls, including deliberately watching several episodes.

## Prototype and limits

Serve `web/display` locally and open `tv-home/index.html`. My home changes layout, starting focus and motion locally. Lounge, Studio and Favourites only are examples of a host-supplied ordered layout. Use `mountHome` with a trusted `createVidaaCatalog`, activity callbacks and a layout of opaque keys. `update` changes details without moving tiles. `resume` refreshes availability and restores focus. Dispose on audience changes. The demo uses fake apps and readings, no device commands. The film simulates opening Moonfin; item-level resume, HDMI, desktop, audio and process controls need actual adapters. Native Rust Home parity is outstanding.

Focus outlines change immediately; lift is 3.5% over 115 ms. Details wait 135 ms then reveal over 155 ms, avoiding a transition for every repeat. Reduced motion removes the lift and animation. Test these at sofa distance. Home and Back remain host responsibilities; Escape closes browser dialogs. No unsolicited video, audio or launch on focus.

Discovery gives up to three eligible items. Runtime is a hard constraint. Recent intentional selection gives a small topic boost, explicit feedback a larger one, and repeated topics a penalty. Recompute on entry, changing time budget or explicit reset. Hide retains a placeholder and undo. This is a testable heuristic, not a learned model. Choices are kept in page memory; layout is local storage. No telemetry. The 30-minute starting budget and three choices are assumptions to test.

## How to test the experience

Compare stable ordering and a version with adaptive suggestions across repeated visits. Keep both versions equally accessible. Counterbalance order across households. Include solo, shared, guest, distracted and background sessions; never assume a device is one person. With consent, record coarse anonymous task outcomes locally. No raw viewing history is necessary. Ask about intended activity before a subset of visits and whether the result was worthwhile afterwards. Sample unprompted visits too: a pre-session question can change behaviour.

| Intent | Behaviour to compare | Ask to disambiguate |
|---|---|---|
| Resume / launch | Presses and time to confirmed target; wrong app, immediate Back, failed launch | Was this what you meant to open? |
| Explore | Accepted discoveries, voluntary returns, rejections, useful surprises | Was browsing itself enjoyable? Would you choose it again? |
| Stop or continue | Explicit next versus autoplay, overshoot of a chosen stopping point | Did you want another episode? |
| Room / process | Time to check or act, return to prior screen, unintended playback interruptions | Did you lose your place? |

Treat missing answers as unknown. A short session, a quick exit, a long browse and a long play can each be good outcomes. Never infer dislike from an interrupted play or infer approval from autoplay alone. Keep explicit exclusions, privacy, successful app handoff and easy exit as constraints. Evaluate after novelty wears off. Promote an adaptive layout only if people more often endorse the outcome without worse access to familiar activities.
