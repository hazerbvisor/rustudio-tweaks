# Desktop Explorer search

[Creator Hub's search methods](https://create.roblox.com/docs/studio/explorer#search-methods) describe the grammar and selection behavior. For example, `is:BasePart Anchored=true` matches anchored parts across subclasses. `Workspace.** tag:"Light Source"` scopes tagged descendants to Workspace. Quote names containing spaces. A bare word matches the instance name. Use `ClassName=Part` for a property comparison or `is:Part` for class inheritance.

## Evidence and coverage

The static reference was Studio version `1c723b482cbb4ba4`, bundled ExplorerPlugin.rbxm (SHA-256 `518e0532ead787d0e0ce76427a5f8bec597aa8582c10a7820fedfb14cfdf864f`). The RBXM Source properties contain Luau bytecode v14. The observations below come from decoding the module records and inspecting the relevant instructions and constants. No plugin code is bundled with Rustudio.

- **SearchBar, prototypes 2 and 3.** On focus loss with Return and a place ID, trim whitespace and skip empty input. Move an exact duplicate to the front, bound each entry to 32767 string bytes and retain ten entries. StudioSettingsContextProvider reads and writes the plugin setting for history. Rustudio saves local JSON per place ID and uses ID 0 for local files.
- **SearchBox and dropdown modules.** Focus on empty input offers filter syntax. History, settings and completions share a dropdown with keyboard selection. SearchBar delegates completion to ExplorerFilter. Rustudio approximates that native service with local reflection, tag and property suggestions. Ordering and the complete set of replacements are unverified.
- **SearchBrowser.** The controls are match count, previous, next, select all and refresh. Matching rows are tracked separately from their visible ancestors. Rustudio evaluates locally when the document or query changes.
- **Studio screenshots supplied with the task.** The idle field is 20 px tall with fill #2C2D33, a 4 px gap before the 20 px settings button, and a divider 4 px below the field. The focus outline is #335FFF. Corner radii and icon sizes are estimates.
- **Insertion settings.** The supplied screenshot shows incrementing off and expansion on. Rustudio chooses the next unused numeric suffix among siblings on collisions. Numbering gaps and uncommon property types have not been checked against a running Studio session.

Tests in the Explorer modules cover the documented query examples, incomplete input, visible ancestors, suggestions and history. The new instance tests cover sibling naming and undo/redo.
