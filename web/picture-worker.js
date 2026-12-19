// Fetches a picture and unpacks it, away from the page. A picture's name is of what is in it, so the
// browser's own cache has it for good.
self.onmessage = async ({ data: { key, url } }) => {
  let bytes = null;
  try {
    const answer = await fetch(url, { credentials: "same-origin" });
    if (!answer.ok) throw new Error(`HTTP ${answer.status}`);
    bytes = await answer.arrayBuffer();
    const type = answer.headers.get("content-type") || "image/webp";
    const bitmap = await createImageBitmap(new Blob([bytes], { type }), {
      premultiplyAlpha: "none",
      colorSpaceConversion: "none",
    });
    const { width, height } = bitmap;
    const context = new OffscreenCanvas(width, height).getContext("2d", { willReadFrequently: true });
    context.drawImage(bitmap, 0, 0);
    bitmap.close();
    const rgba = context.getImageData(0, 0, width, height).data.buffer;
    self.postMessage({ key, rgba, width, height }, [rgba]);
  } catch {
    // A browser that cannot do this leaves it to the page. Nothing at all: there is no picture.
    self.postMessage({ key, bytes }, bytes ? [bytes] : []);
  }
};
