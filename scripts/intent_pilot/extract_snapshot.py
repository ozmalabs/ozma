"""Cold-path adapter. Extract only changed JS regions in one interpreter."""

import json
import sys

from ozagia.index.js_graph import aperture_input

if __name__ == '__main__':
    sources = json.load(sys.stdin)
    json.dump({name: aperture_input(text.encode()) for name, text in sources.items()},
              sys.stdout, separators=(',', ':'))
