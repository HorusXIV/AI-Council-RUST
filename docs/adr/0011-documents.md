# 11. Documents: their own text first, an OCR model only where there is a picture

Date: 2026-12-29. State: accepted.

**Decision.** `ai-council read` takes PDF files into a library of searchable text (`state/documents.db`), page by page.

- The programs of Poppler (`pdfinfo`, `pdftotext`, `pdfimages`, `pdftoppm`) open the file in the sandbox, without
  network and with limits, because a PDF can come from anywhere. What they leave behind is only read if it is a normal
  file.
- A page with enough text of its own is taken as it is. A page with a large picture, or with text that cannot be used,
  goes as a picture to `glm-ocr` of Planet Express. On a page with both, both texts are kept.
- Unless `fhnw_allowed` in the configuration is true, nothing leaves this computer, and pages with pictures are named as
  not read. Documents never go to Anthropic, OpenAI or Google by this way.
- Each page keeps the id of its document (from the content of the file), its number, and whether its text was in the
  document or read from a picture, because the second can contain mistakes.

- `ai-council ask` sends the pages that contain words of the question to `dsv41-flash` and prints the answer with the
  pages that the model names. The program checks that these pages exist, not that they say what the answer claims.

**Why no vector database.** Words are found with the full-text search that SQLite already has. A search by meaning would
need a second model and a second store; it is worth that only when somebody misses it.

**Documents for a job.** `run --document <id>` writes the text of a document into `artifacts/<job>/documents`. Juniors
see this folder read-only as `/documents` in their sandbox, and their prompt names the files. That needs `fhnw_allowed`
in the configuration, because they work with Planet Express. Claude, Codex and Gemini are only told how many documents
there are. What a junior writes from a document into code or messages is part of the job, though: if the job is
`external_allowed`, they can see that.
