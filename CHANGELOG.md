# Changelog

## [0.2.0] - not released yet

### Added

- a setting for the number of entries to keep
- pages in the list
- many more translations

### Fixed

- the applet no longer crashes at every start after a favorite is deleted
- Enter after a search copies the entry that is shown
- what you copied stays on the clipboard after the app you copied from is closed: the last copy is put back, not the first favorite, and nothing in private mode. It no longer depends on which window has the keyboard
- plugging in a screen or a device no longer replaces the clipboard
- entries that password managers mark as secret are not kept
- the history can only be read by you, and deleted entries are removed from the file
- the age and number limits apply as you copy, not only at start
- the search field takes what you type as soon as the popup opens
- the arrow keys scroll the list
- screenshots in the list no longer make the popup stall
- no empty last page
- much less output in the system log
- less memory use
- fewer freezes on copy and paste
- apps that hand out one kind of content at a time no longer lose any of it

### Changed

- update libcosmic
- vendor wl-clipboard code
- `--version` argument

## [0.1.0] - 2024-11-19

First release of the clipboard manager
