import { Bookmark, Link2, ListTree, Tags, type LucideIcon } from "lucide-react";

import type { RibbonCommand, StudioCommands } from "@/components/document-editor/pdf-studio/pdf-studio-ribbon";

type StructureTab = "fields" | "bookmarks" | "metadata" | "links";

/** QF-9330: a ribbon command that opens the document-structure editor (a guest has no saved document to edit). */
function structureCommand(guest: boolean, ready: boolean, commands: StudioCommands, id: string, icon: LucideIcon, label: string, tab: StructureTab, hint: string): RibbonCommand {
  return guest
    ? { id, icon, label, hint: `${hint} Sign in to use it.`, disabled: true }
    : { id, icon, label, hint, disabled: !ready, onClick: () => commands.openStructure(tab) };
}

/** The Forms tab's field command and the Document group (bookmarks, properties, links) that open the structure editor. */
export function structureCommands(guest: boolean, ready: boolean, commands: StudioCommands) {
  return {
    fields: structureCommand(guest, ready, commands, "createFields", ListTree, "Create fields", "fields", "Add form fields to the PDF, or edit its fields: name, label, options, position and value."),
    document: [
      structureCommand(guest, ready, commands, "structureBookmarks", Bookmark, "Bookmarks", "bookmarks", "Add, rename, move or delete the PDF's bookmarks."),
      structureCommand(guest, ready, commands, "structureProperties", Tags, "Properties", "metadata", "Edit the title, author, subject and keywords."),
      structureCommand(guest, ready, commands, "structureLinks", Link2, "Edit links", "links", "Change or delete a link, or add one by position."),
    ],
  };
}
