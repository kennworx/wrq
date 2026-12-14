## 1. UI (#222 step 1)

- [x] Tests in `ui/tests/frontPage.test.tsx`, shown failing, then the header and the Running card.

## 2. Spec and preview

- [x] Add the requirements to the `web-queue` spec; `just shots` captures the Running card.
- [x] Run strict OpenSpec validation; self-review; open the Merge Request.

## 3. Queue and Frozen and paused cards (#223)

- [x] Tests in `ui/tests/frontPage.test.tsx`, shown failing, then the Queue and Frozen and paused cards, the priority shown only when not the default, and the `front-queue` shots.
- [x] Run strict OpenSpec validation; self-review; open the Merge Request.

## 4. Ended jobs page (#224)

- [x] Tests in `ui/tests/ended.test.tsx`, shown failing, then the `/ended` page, its header tab, the coordinator serving `/ended`, and the `ended` shots.
- [x] Add the Ended jobs requirement and the header tab to the `web-queue` spec; run strict OpenSpec validation; self-review; open the Merge Request.

## 5. Back to the Ended jobs page (#307)

- [x] Tests in `ui/tests/ended.test.tsx`; restore the Ended jobs page of #224, delete the History page, its tab and the `/history` path (the coordinator no longer serves it) and add no redirect.
- [x] The Host config tab becomes an icon-only button at the right end of the header.
- [x] Update the `web-queue` spec; run strict OpenSpec validation; self-review; open the Merge Request.
