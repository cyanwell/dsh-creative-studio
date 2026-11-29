# Third-Party Notices

This file records scoped notices known for this repository. It does not grant rights to user data, model weights, APIs, or unrelated upstream projects. The top-level MIT license applies to project-owned material only; third-party material retains its own notice and terms.

## Prompt Workbench

The Prompt Workbench crate adapts prompt parsing and compilation algorithms from Prompt Workbench by studio2 contributors. Its original MIT notice, including the upstream copyright statement, is retained in crates/prompt-workbench/THIRD_PARTY_NOTICES.md. That notice applies to the identified adapted algorithms. Do not interpret it as permission to redistribute the separate character, tag, style, image, or other data corpus. User-provided catalogs are not bundled in this repository.

## 丹房 workflow

`crates/studio-core/src/danfang.rs` adapts the `graph()` builder and workflow defaults from `dsh-comfyui-panel` 0.1.0 (`index.js`). The source package declares MIT in its manifest. The Rust adaptation retains the workflow topology and sampling defaults.

## Image Generation Protocol Reference

The ComfyUI result retrieval in `crates/studio-core/src/comfy_service.rs` follows the history and output download protocol implemented by [dsh-image-gen](https://github.com/shanliuling/dsh-image-gen) 0.8.5, whose package declares Apache-2.0. Studio implements this flow in Rust.

The OpenAI-compatible edit request encoder in `crates/studio-core/src/lib.rs` adapts the request shapes implemented by `generateOpenAICompatibleImage` and `editOpenAICompatibleImage` in `dsh-image-gen` 0.8.5 (`lib/index.js`, lines 7971–8076), with the corresponding format type in `lib/types/openai-compatible.d.ts`. Copyright © 2026 shanliuling. The package is licensed under Apache-2.0; its original license text is retained in [`dsh-image-gen-APACHE-2.0-LICENSE.txt`](dsh-image-gen-APACHE-2.0-LICENSE.txt). Studio's Rust implementation is modified from the JavaScript source shape.

A separate, earlier image-generation upstream was described to the project as Apache-2.0 and used as a protocol/reference point. This documentation review did not identify a confirmed copied source file or code segment from that separate upstream. This paragraph does not cover the explicitly identified dsh-image-gen adaptation above.


## Dependencies

Rust and Node dependencies retain the license terms declared by their respective upstream projects and package metadata. This repository-level notice does not replace a generated dependency license inventory or the notices required by a release package.
