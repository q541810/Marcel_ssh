import { createMarkdownParser, type MarkdownRequest, type MarkdownResponse } from './markdownProcessor';

const scope = self as unknown as {
  onmessage: (event: MessageEvent<MarkdownRequest>) => void;
  postMessage: (message: MarkdownResponse) => void;
};
const parse = createMarkdownParser();
scope.onmessage = ({ data }) => {
  try {
    scope.postMessage(parse(data));
  } catch {
    // Never echo conversation content or parser diagnostics through error logs.
    scope.postMessage({ id: data.id, error: true });
  }
};
