import * as React from "react";
import { createRoot } from "react-dom/client";
import { PdfStudio, StudioHostProvider, plainStudioHost } from "../src/index";

/**
 * A standalone page that opens a PDF from the visitor's own disk in PDF Studio. It uses the plain host (fetch, anchors,
 * window.location), so editing and download work with no backend; Save and Share send the visitor to "#sign-in".
 * Serve the staged engine at /editor-engine/ (npm run stage-engine).
 */
function Demo() {
  const [file, setFile] = React.useState<File | null>(null);
  if (!file) {
    return (
      <div className="picker">
        <h1>PDF Studio</h1>
        <p>Open a PDF from your computer. Nothing is uploaded.</p>
        <input type="file" accept="application/pdf" onChange={(event) => setFile(event.target.files?.[0] ?? null)} />
      </div>
    );
  }
  return (
    <StudioHostProvider host={plainStudioHost}>
      <div className="wf-studio-root" style={{ height: "100%" }}>
        <PdfStudio
          documentId=""
          versionId=""
          versionNumber={1}
          title={file.name}
          local={{ file, signInHref: "#sign-in", signUpHref: "#sign-up", backHref: "#" }}
        />
      </div>
    </StudioHostProvider>
  );
}

createRoot(document.getElementById("root")!).render(<Demo />);
