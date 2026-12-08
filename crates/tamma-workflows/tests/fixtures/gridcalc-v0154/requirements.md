# Requirements

## What is being built

Add Sort A→Z and Sort Z→A toolbar buttons. They reorder the whole rows of the selected range by the active cell's column, using the values the cells show. A qualifying header row stays in place. Mixed columns follow an Excel-like order: empty cells always go last and rows with equal keys keep their order. A formula in a moved row adjusts its references the way copy/paste does, and formulas outside the sorted rows are left alone. Each sort is one undo step, is saved to storage and matches `npm run calc`. Two reported bugs are also fixed. Bug 1: dependent cells show stale values or 0 after an edit, depending on how the sheet was built, and the page and CLI can disagree. Bug 2: deleting the last row(s) or column of a range turns the total into #CYCLE! instead of shrinking the range. SPEC.md documents the sort, and new tests cover the sort and both fixes.

## Acceptance criteria

- AC-1: The toolbar shows a 'Sort A→Z' button with data-testid="sort-asc" and a 'Sort Z→A' button with data-testid="sort-desc", next to the existing insert/delete and undo/redo buttons. No keyboard shortcut triggers either sort. [asks ASK-2, ASK-5]
- AC-2: Given A2:C5 holds rows with no qualifying header, the selection is A2:C5, and the active cell (the cell clicked first) is in column B, when the user clicks sort-asc, then rows 2–5 of A2:C5 are reordered as whole rows (A, B and C move together) so that column B is in ascending order. [asks ASK-2, ASK-5, ASK-12]
- AC-3: Given The selection is B2:C5 and cells in A2:A5, D2:D5, row 1 and row 6 hold values, when the user clicks sort-asc or sort-desc, then every cell outside B2:C5 keeps its content and position, and only cells inside B2:C5 move. [asks ASK-12]
- AC-4: Given The selection is a single cell, when the user clicks sort-asc or sort-desc, then the sheet does not change and no undo step is recorded (Undo then undoes the previous action). [asks ASK-5]
- AC-5: Given The selection is A1:B4, A1="Item", B1="Price", and B2:B4 hold numbers, when the user sorts in either direction, then row 1 stays in place and only rows 2–4 are reordered. [asks ASK-20]
- AC-6: Given The first selected row's non-blank cells are all text, it also has blank cells, and at least one cell below it in the selection holds a number, when the user sorts, then the first selected row is treated as a header and stays in place. [asks ASK-20]
- AC-7: Given The first selected row has a non-blank cell that holds a number, TRUE/FALSE or an error value, when the user sorts, then no row is treated as a header and every selected row, including the first, is sorted. [asks ASK-20]
- AC-8: Given The first selected row is all text and no cell below it in the selection holds a number (for example, an all-text list), when the user sorts, then every selected row, including the first, is sorted. [asks ASK-20]
- AC-9: Given The key column holds the numbers 10, 9 and 100, when the user clicks sort-asc, then the order is 9, 10, 100; sort-desc gives 100, 10, 9. [asks ASK-13]
- AC-10: Given The key column holds the text values "banana", "Apple" and "cherry", when the user clicks sort-asc, then the order is Apple, banana, cherry (case is ignored); sort-desc gives cherry, banana, Apple. [asks ASK-13, ASK-21]
- AC-11: Given The key column holds a mix of numbers, text, TRUE, FALSE, an error value and empty cells, when the user clicks sort-asc, then the rows are ordered numbers ascending, then text A→Z, then FALSE, then TRUE, then error values, then empty cells. [asks ASK-21]
- AC-12: Given The same mixed key column as AC-11, when the user clicks sort-desc, then the rows are ordered error values, then TRUE, then FALSE, then text Z→A, then numbers descending, then empty cells last. [asks ASK-21]
- AC-13: Given Several rows share the same key, and other rows have different error values (for example #DIV/0! and #REF!) as keys, when the user sorts in either direction, then rows with equal keys, including all rows with error keys, keep their original relative order. [asks ASK-21]
- AC-14: Given The key column holds formulas whose shown results differ from the order of their formula text, when the user sorts, then rows are ordered by the shown results of the formulas. [asks ASK-13]
- AC-15: Given A list with Quantity in B, Price in C, and D2 = "=B2*C2", when a sort moves row 2 to row 4, then D4 holds "=B4*C4" and shows that row's quantity times its price. [asks ASK-14]
- AC-16: Given A formula in a sorted row contains $A$1, $A1 and A$1 references, when the sort moves its row, then $A$1 is unchanged, $A1 keeps column A and shifts its row by the move distance, and A$1 keeps row 1. [asks ASK-14]
- AC-17: Given A formula in a sorted row has a relative reference to a different row (for example "=B1" in row 2), when the sort moves that row by n rows, then the reference shifts by n rows along with the formula and does not follow the cell it used to point to. [asks ASK-14]
- AC-18: Given A formula in a sorted row has a relative reference that would land outside A1:Z50 after the move, when the sort moves that row, then that reference becomes #REF! in the formula text. [asks ASK-14]
- AC-19: Given A list in A2:B6 with "=SUM(B2:B6)" in B7, plus another formula outside the selection that refers to a cell inside it, when the user sorts A2:B6 in either direction, then the formula text of B7 and of every other formula outside the sorted rows is unchanged, and B7 shows the same total as before. [asks ASK-1, ASK-15, ASK-22]
- AC-20: Given A sheet with formulas has just been sorted, when the user presses Undo once, then every cell's content, including formula text, and every shown value are exactly as they were before the sort. [asks ASK-16]
- AC-21: Given A sort has been undone, when the user presses Redo, then the sheet is in the same sorted state as right after the sort. [asks ASK-16]
- AC-22: Given A sheet has been sorted, when the page is reloaded, then the sorted contents load from browser storage key gridcalc:sheet and the page shows the sorted sheet. [asks ASK-16]
- AC-23: Given A sorted sheet is exported, when `npm run calc` is run on the exported file, then every cell value it prints equals the value the page shows. [asks ASK-10, ASK-16]
- AC-24: Given A list was entered bottom-up (the total formula entered before the cells it adds up), when the user changes a value in the list, then the total shows the correct new value at once, with no further clicks. [asks ASK-3, ASK-4, ASK-6, ASK-7, ASK-17]
- AC-25: Given The total formula sits above the list it adds up, when the user changes a value in the list, then the total shows the correct new value at once and never shows a stale value or 0. [asks ASK-6, ASK-7, ASK-17]
- AC-26: Given A chain of formulas (for example C1 depends on B1, which depends on A1) was entered in any order, when the user edits A1, then B1 and C1 both show their correct values at once. [asks ASK-7, ASK-17]
- AC-27: Given A sheet built bottom-up or with the total above the list has been edited, when the page is reloaded and the exported sheet is run through `npm run calc`, then the reloaded page and the CLI both show the same correct values as the page showed right after the edit. [asks ASK-7, ASK-10, ASK-17]
- AC-28: Given A1:A5 hold numbers and A7 holds "=SUM(A1:A5)", when the user deletes row 5, then the total formula (now in A6) reads "=SUM(A1:A4)", shows the sum of the remaining cells and does not show #CYCLE!. [asks ASK-6, ASK-8, ASK-18]
- AC-29: Given A1:A5 hold numbers and A7 holds "=SUM(A1:A5)", when the user deletes rows 4–5 together, then the total formula reads "=SUM(A1:A3)" and shows the sum of A1:A3, not #CYCLE!. [asks ASK-8, ASK-18]
- AC-30: Given A1:C1 hold numbers and E1 holds "=SUM(A1:C1)", when the user deletes column C, then the total formula (now in D1) reads "=SUM(A1:B1)", shows the sum of A1:B1 and does not show #CYCLE!. [asks ASK-8, ASK-18]
- AC-31: Given A1:A5 hold numbers and A7 holds "=SUM(A1:A5)", when the user deletes a middle row such as row 3, then the total formula reads "=SUM(A1:A4)" and shows the sum of the remaining values, as it does today. [asks ASK-8, ASK-11]
- AC-32: Given A sheet with "=SUM(A1:A3)" in a cell below row 3, or a range whose columns are all deleted, when the user deletes rows 1–3, or every column the range covers, then that reference becomes #REF! in the formula text (for example "=SUM(#REF!)"). [asks ASK-18]
- AC-33: SPEC.md, under "Editing operations", documents the Sort A→Z and Sort Z→A controls and every sort rule: the active-cell key, the single-cell no-op, which rows move, the header rule, the key order in both directions, empty cells last, stability, formula adjustment, untouched outside formulas, and the single undo step. [asks ASK-5, ASK-9]
- AC-34: New automated tests exist for the sort (order, header rule, formula adjustment, undo/redo, storage and CLI agreement), for Bug 1 (bottom-up, total-above-list and chained dependents) and for Bug 2 (last row, last rows, last column, and whole range deleted). Tests that assert formula text compare it exactly, for example "=B2*C2". [asks ASK-19]
- AC-35: `npm run test` and `npm run lint` both exit with status 0 on the final change. [asks ASK-23]
- AC-36: All tests that existed before this change (formulas, copy/paste, insert/delete, undo/redo, import/export, storage) still pass, and none was removed or weakened. [asks ASK-11]
- AC-37: The diff adds no dependencies to package.json, adds no build step, leaves the "scripts" section of package.json unchanged, and follows CONTRIBUTING.md. [asks ASK-9]

## Out of scope

- Multi-column (multi-level) sort or a custom sort dialog
- Sorting columns left-to-right instead of rows
- Keyboard shortcuts for the sort buttons

## Assumptions

- Error values (#DIV/0!, #REF!, #NAME?, #VALUE!, #CYCLE!, #ERROR!) sort after TRUE in A→Z and first in Z→A. All error values count as equal, and rows with error keys keep their original relative order.
- A formula in a moved row adjusts its references like copy/paste: relative parts shift by the row distance, $-fixed parts stay, and a reference landing outside A1:Z50 becomes #REF!.
- With a single cell selected, both sort buttons do nothing and record no undo step.
- The sort buttons sit next to the insert/delete and undo/redo toolbar buttons and have no keyboard shortcut.
- Deleting every row or column that a range reference covers turns that reference into #REF! in the formula text.
- The active cell is the cell clicked first when making the selection.
- The header rule and the sort keys use the values the cells show (formula results), and the header rule looks at every column of the selection.

