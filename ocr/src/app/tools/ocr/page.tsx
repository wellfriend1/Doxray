import type { Metadata } from "next";

import { JsonLd, PublicToolGuide } from "@/components/public/public-tool/public-tool-guide";
import { PublicOcrTool } from "@/components/public/public-tool/public-ocr-tool";
import { PublicToolPage } from "@/components/public/public-tool/public-tool-page";
import { PublicToolWorkspace } from "@/components/public/public-tool/public-tool-workspace";
import { PublicToolTrail } from "@/components/public/public-tool/public-tool-trail";
import { STUDIO_OCR_CARD } from "@/components/studio/studio-cards";
import { ToolIcon } from "@/components/tool-icons/tool-icon";
import { publicPageMetadata } from "@/lib/public-site-metadata";
import { STUDIO_CATALOG, STUDIO_FREE_RULES, studioContinueTools } from "@/lib/studio/catalog";
import { OCR_PAGE_GUIDE as GUIDE, PUBLIC_TOOLS_ORIGIN, publicPageJsonLd, publicRelatedTools, publicToolLine } from "@/lib/studio/public-seo";

export const dynamic = "force-static";

export const metadata: Metadata = publicPageMetadata({
  title: GUIDE.title,
  description: GUIDE.description,
  canonical: `${PUBLIC_TOOLS_ORIGIN}${GUIDE.path}`,
});

/**
 * `/tools/ocr`: OCR (Beta) in the public tool design, with every job option a
 * guest may send, and its guide and structured data under the sheet (QF-2702).
 */
export default function ToolsOcrPage() {
  // QF-3170: OCR is the `ocr-pdf` document operation in the shared tool workspace (W7) once the catalogue lists it.
  const found = STUDIO_CATALOG.groups.flatMap((group) => group.tools).find((tool) => tool.id === "ocr-pdf") ?? null;
  // QF-5500: the head shows the public line, not the API catalogue's description.
  const ocr = found ? { ...found, description: publicToolLine(found) } : null;
  return (
    <PublicToolPage
      ui="public-ocr-page"
      compact={ocr !== null}
      after={
        <>
          <PublicToolGuide name={GUIDE.name} lead={GUIDE.lead} stepsTitle={GUIDE.stepsTitle} steps={GUIDE.steps} settings={GUIDE.settings} faqs={GUIDE.faqs} related={publicRelatedTools("ocr-pdf")} />
          <JsonLd data={publicPageJsonLd(GUIDE)} />
        </>
      }
    >
      {ocr ? (
        <PublicToolWorkspace tool={ocr} preset={null} rules={STUDIO_FREE_RULES} trail={[{ label: "Tools", href: "/tools" }, { label: "OCR" }]} continueTools={studioContinueTools()} icon={<ToolIcon tool="ocr" size={72} />} />
      ) : (
      <PublicOcrTool
        rules={STUDIO_FREE_RULES}
        badge={STUDIO_OCR_CARD.badge}
        icon={<ToolIcon tool="ocr" size={72} />}
        trail={<PublicToolTrail items={[{ label: "Tools", href: "/tools" }, { label: "OCR" }]} />}
      />
      )}
    </PublicToolPage>
  );
}
