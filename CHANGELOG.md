# Changelog

## 0.1.60 — 2027-01-02

- Files offers Open With when no app is set for a document. It handles moves and replacements on shared folders more reliably, including when a server is slow to respond.

## 0.1.59 — 2027-01-01

- If a server address is invalid, Files keeps what you typed and shows an example so you can correct it.

## 0.1.58 — 2027-01-01

- Photo previews appear sooner and look sharper on scaled displays. Local folders also show changes sooner.

## 0.1.57 — 2026-12-31

- Copying many large photos from a server share is faster. Files refuses a file that the share sent only partly.

## 0.1.56 — 2026-12-31

- The Assistant shows which file it wants to change. Copying several selected photos to a server share is faster, and an interrupted copy is cleared up when the share is back. In a preview, the arrow keys show the next file. Files says why a typed location cannot open.

## 0.1.55 — 2026-12-30

- Moving files between server shares now removes the originals after the copies are verified. Downloading many small files from a server is faster.

## 0.1.54 — 2026-12-30

- Open server folders now refresh every five seconds.

## 0.1.53 — 2026-12-30

- Apps can keep working with the files you opened in them. The first window uses your chosen light or dark colors immediately. The app also redraws more reliably with software rendering.

## 0.1.52 — 2026-12-29

- The system disk appears once under Computer. When you correct a failed download and start it again, the old error message goes away.

## 0.1.51 — 2026-12-29

- The Assistant can move your files after you allow it, and Undo brings them back.
- Copying or moving files from a server folder no longer goes wrong when a file has just grown.

## 0.1.50 — 2026-12-29

- See access permissions, backup status and checksums together in Properties. You can also correct a failed download and try again.

## 0.1.49 — 2026-12-28

- Press Shift+F10 or the Menu key to open the right-click menu for the selected file or the folder background.

## 0.1.48 — 2026-12-28

- You can remove failed downloads from the list.
- Search results stay visible when you narrow a search after scrolling.

## 0.1.47 — 2026-12-28

- Files explains invalid download addresses and speed limits. Cancelling cloud sign-in no longer shows an error.

## 0.1.46 — 2026-12-28

- Renaming a file keeps its extension only once.

## 0.1.45 — 2026-12-26

- In full screen, the app reaches every edge of the screen.

## 0.1.44 — 2026-12-26

- Copying many small files is faster, especially on network drives.
- Files explains when an archive needs a password, a missing part or a different compression method.
- Other apps can show a file in its folder without opening it.

## 0.1.43 — 2026-12-26

- Copying to memory sticks, network drives and slow disks is more reliable: Files waits until the drive has finished writing and removes unfinished copies.
- Copies and moves keep running when you close the window.
- Delete folders from the Trash, and see the Trash of network shares.
- Rename files, move them to the Trash and extract archives on drives that don't support every Linux feature.
- Overlapping copies ask one after the other, and Files names the item that stops a folder copy.
- Copies keep access rules and extra file attributes.

## 0.1.42 — 2026-12-24

- Shares of a paired enzimOS Server appear in the sidebar, with how each one is protected.

## 0.1.41 — 2026-12-23

- Open With lets you search every installed app.
- Properties and the dialog for files that already exist have a new, clearer layout.
- If you stop a move, the finished files stay in place and no original is lost.
- Undo takes back every file of an operation at once, and says plainly why when it can't.
- Files you open appear in Recent files.
- Renaming in place shows whole letters, and a refused name says why.
- Settings has a sidebar with its pages.
- Everything in the app grows with the text size you choose in Settings.
- Menus are calmer and wide enough for their text, and tooltips appear only where an icon needs explaining.
- The new texts are available in all supported languages.

## Unreleased

- Settings has its pages in a sidebar, and every setting has an icon and a row of its own.
- The places in the sidebar are as far apart as the locations below them.

## 0.1.40 — 2026-12-22

- Press Escape to close the search bar or a file conflict dialog, and choose Keep both when a file already exists.
- Search results show which subfolder each file is in.
- The Permissions section in Properties no longer hides the other sections.
- Error messages are shorter and go away on their own.
- Ctrl+N opens a new window. Use Ctrl+Alt+N for a new file.
- Enter opens the selected files, and Files opens Home when the last folder no longer exists.
- More of the menus are translated.

## 0.1.39 — 2026-12-21

- Enforce single-writer D-Bus ownership when Files runs independently with the center feature enabled.

## 0.1.38 — 2026-12-21

- Discover and launch Terminal from Open in Terminal in both native and Flatpak Files.

## 0.1.37 — 2026-12-20

- Add Assistant tools to search, open, rename, and move files to Trash.

## 0.1.36 — 2026-12-20

- Let Assistant inspect the current folder and request access to a specific subfolder.

## 0.1.35 — 2026-12-20

- Open About in Settings to see the app version, licence, website and source code.

## 0.1.34 — 2026-12-20

- This update includes enzUI support for clearing search fields and more even borders around full-width content.

## 0.1.33 — 2026-12-18

- Files clears cached thumbnails older than 180 days at startup. In General settings, you can now choose to remove items from your home Trash after 30 days. This option is off by default.

## 0.1.32 — 2026-12-16

- Screen readers can now see and read the app.

## 0.1.31 — 2026-12-16

- The app command is now enzim-files, and integration with the desktop uses the dev.enzim service names.

## 0.1.30 — 2026-12-15

- The app ID is now dev.enzim.Files.

## 0.1.13 — 2026-12-02

- Folder searches and file type lookups are faster. Paste explains when the destination runs out of space. Use touch to scroll, hold to drag files, and pinch to zoom previews.

## 0.1.12 — 2026-12-02

- Copying text from an image uses the app's selected language.

## 0.1.11 — 2026-12-02

- Folders with many items sort and lay out faster.

## Unreleased

- Copy recognized text from PNG, JPEG and WebP files through the image context menu.

## 0.1.6 — 2026-11-30

- Translate the app into the supported desktop languages.

## 0.1.5 — 2026-11-30

- Show the local deletion time in Trash and offer Undo after moving one item to Trash.
- Give context menu labels and keyboard shortcuts more room.

## 0.1.2

- Video previews stay visible between frames while you browse.
- The Network view explains how discovery works and gives you a shortcut to the relevant Settings page.

## 0.1.0 — 2026-11-17

- Browse folders, mounted volumes and remote locations.
- Public enzUI Alpha 0.2 with native themes and system/theme fonts.
