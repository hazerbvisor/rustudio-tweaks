# UIBlur and place publishing

Roblox's [UIBlur Studio beta announcement](https://devforum.roblox.com/t/studio-beta-uiblur/5025072) restricts publishing live games containing UIBlur during the Studio beta.

Rustudio enforces the documented restriction locally. Publish and Publish As check the classes under the roots included in place serialization. The error lists up to five paths. Opting out, renaming the instance or disabling the effect leaves the class in the place. Save to File and unpublished Save to Roblox remain available. Remove the class from the registry's publish restrictions when live support ships.

Run `cargo test --workspace beta_publish` for the offline regression tests. The local fixture in [check.sh](check.sh) also exercises Publish with the flag off and Publish As with it on.
