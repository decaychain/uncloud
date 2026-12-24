import { Editor } from "@tiptap/core";
import Link from "@tiptap/extension-link";
import Placeholder from "@tiptap/extension-placeholder";
import Underline from "@tiptap/extension-underline";
import StarterKit from "@tiptap/starter-kit";

const editors = new Map();

function normalizedHtml(editor) {
  const html = editor.getHTML().trim();
  return html === "<p></p>" ? "" : html;
}

// `initial` marks the editor's own rendering of the given content, which is
// not something the user wrote.
function dispatchState(id, editor, initial = false) {
  window.dispatchEvent(new CustomEvent("uncloud:mail-editor-change", {
    detail: {
      id,
      initial,
      html: normalizedHtml(editor),
      text: editor.getText({ blockSeparator: "\n\n" }).trim(),
    },
  }));
}

function destroy(id) {
  const current = editors.get(id);
  if (!current) {
    return;
  }
  current.destroy();
  editors.delete(id);
}

function mount(id, content) {
  const element = document.getElementById(id);
  if (!element) {
    return false;
  }

  destroy(id);

  const editor = new Editor({
    element,
    extensions: [
      StarterKit.configure({
        heading: false,
        horizontalRule: false,
        code: false,
        codeBlock: false,
      }),
      Underline,
      Link.configure({
        autolink: true,
        linkOnPaste: true,
        openOnClick: false,
        protocols: ["mailto"],
      }),
      Placeholder.configure({
        placeholder: "Write your message...",
      }),
    ],
    content: content && content.trim() ? content : "<p></p>",
    editorProps: {
      attributes: {
        class: "uc-mail-editor-prose",
      },
    },
    onUpdate: ({ editor }) => dispatchState(id, editor),
    onCreate: ({ editor }) => dispatchState(id, editor, true),
  });

  editors.set(id, editor);
  return true;
}

function linkTarget(input) {
  if (/^(https?|mailto):/i.test(input)) {
    return input;
  }
  if (/^[^\s/@]+@[^\s/@]+$/.test(input)) {
    return `mailto:${input}`;
  }
  // Without a scheme the recipient's mail app has nothing to open.
  return /^[a-z][a-z0-9+.-]*:(?!\d)/i.test(input) ? null : `https://${input}`;
}

function setLink(editor) {
  const current = editor.getAttributes("link").href || "";
  const next = window.prompt("Link URL", current);
  if (next === null) {
    return;
  }
  const value = next.trim();
  if (!value) {
    editor.chain().focus().extendMarkRange("link").unsetLink().run();
    return;
  }
  const href = linkTarget(value);
  if (!href) {
    window.alert("Links can start with https://, http:// or mailto:.");
    return;
  }
  editor.chain().focus().extendMarkRange("link").setLink({ href }).run();
}

function command(id, action) {
  const editor = editors.get(id);
  if (!editor) {
    return false;
  }

  switch (action) {
    case "bold":
      editor.chain().focus().toggleBold().run();
      break;
    case "italic":
      editor.chain().focus().toggleItalic().run();
      break;
    case "underline":
      editor.chain().focus().toggleUnderline().run();
      break;
    case "bulletList":
      editor.chain().focus().toggleBulletList().run();
      break;
    case "orderedList":
      editor.chain().focus().toggleOrderedList().run();
      break;
    case "blockquote":
      editor.chain().focus().toggleBlockquote().run();
      break;
    case "link":
      setLink(editor);
      break;
    case "undo":
      editor.chain().focus().undo().run();
      break;
    case "redo":
      editor.chain().focus().redo().run();
      break;
    default:
      return false;
  }

  dispatchState(id, editor);
  return true;
}

window.UncloudMailEditor = {
  mount,
  destroy,
  command,
};
