type Props = {
  src: string;
  fileName: string;
};

/**
 * In-app PDF preview using the webview's native PDF rendering via <embed>.
 */
export function PdfPreview({ src, fileName }: Props) {
  return (
    <div className="pdf-preview">
      <embed
        className="pdf-preview__embed"
        src={src}
        type="application/pdf"
        title={fileName}
      />
    </div>
  );
}
