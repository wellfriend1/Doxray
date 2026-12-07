/**
 * @wellfriendpdf/editor: PDF Studio, the Wellfriend document editor, as a React package.
 *
 * The editor itself (`PdfStudioEditor`) is the same code the Wellfriend website runs. It talks to your site only
 * through the host (`StudioHostProvider`, see README.md) and runs the PDF engine in a browser worker.
 */
export { PdfStudioEditor as PdfStudio, PdfStudioEditor } from "@/components/document-editor/pdf-studio/pdf-studio-editor";
export type { LocalEditorSource } from "@/components/document-editor/pdf-studio/pdf-studio-editor";
export {
  StudioHostProvider,
  StudioLink,
  plainStudioHost,
  studioRequest,
  useStudioHost,
} from "@/components/document-editor/pdf-studio/host";
export type { StudioHost, StudioLinkProps, StudioPaths, StudioRouter } from "@/components/document-editor/pdf-studio/host";
export { PdfStudioStructureDialog } from "@/components/document-editor/pdf-studio/pdf-studio-structure";
