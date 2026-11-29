# Third-Party Notices

This file records scoped notices known for this repository. It does not grant rights to user data, model weights, APIs, or unrelated upstream projects. The top-level MIT license applies to project-owned material only; third-party material retains its own notice and terms.

## Prompt Workbench

The Prompt Workbench crate adapts prompt parsing and compilation algorithms from Prompt Workbench by studio2 contributors. Its original MIT notice, including the upstream copyright statement, is retained in crates/prompt-workbench/THIRD_PARTY_NOTICES.md. That notice applies to the identified adapted algorithms. Do not interpret it as permission to redistribute the separate character, tag, style, image, or other data corpus. User-provided catalogs are not bundled in this repository.

## 丹房 workflow

`crates/studio-core/src/danfang.rs` adapts the `graph()` builder and workflow defaults from `dsh-comfyui-panel` 0.1.0 (`index.js`). The source package declares MIT in its manifest. The Rust adaptation retains the workflow topology and sampling defaults.

## Image Generation Protocol Reference

The ComfyUI result retrieval in `crates/studio-core/src/comfy_service.rs` follows the history and output download protocol implemented by [dsh-image-gen](https://github.com/shanliuling/dsh-image-gen) 0.8.5, whose package declares Apache-2.0. Studio implements this flow in Rust.

An earlier image-generation upstream was described to the project as Apache-2.0 and used as a protocol/reference point. This documentation review did not identify a confirmed copied upstream file or code segment, and does not establish that any source files are derived from that project. No third-party Apache-2.0 license text or copyright grant is reproduced here, and no Apache-2.0 permission is extended to this repository. If a concrete copied source is identified, record the upstream project, exact files/segments, copyright and license notice, and applicable Apache-2.0 terms before distribution.

## Dependencies

Rust and Node dependencies retain the license terms declared by their respective upstream projects and package metadata. This repository-level notice does not replace a generated dependency license inventory or the notices required by a release package.
