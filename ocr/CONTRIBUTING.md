# Contributing to wellfriend-ocr

This repository is the **ocr** component of the Wellfriend monorepo and keeps the **same file layout** as the main repository.

- The main `wellfriend` repository stays the source of everything. You may change code here or in main; keep both in step with `scripts/components/wf-components.py` (`sync-down` main to here, `sync-up` here to main). The owned paths are in `.component/paths.txt`.
- There is no CI/CD on GitHub (Actions are disabled). Build and test on the VM.
- Never commit secrets, customer data or private documents.
