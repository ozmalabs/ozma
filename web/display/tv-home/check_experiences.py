"""Assemble evidence from passed behavioural gates. Visual judgement stays manual."""
import json
from pathlib import Path
import sys
from PIL import Image

SCENARIOS = [
    ('Reading', 'Which changes were requested and which were confirmed?',
     'reading reading-result', 'native-reading native-reading-result'),
    ('Listening', 'Can you recognise the same music across surfaces?',
     'home-media-music browser-media-music connections', 'native-media-music'),
    ('Watching', 'Can you distinguish the destination from the observed playhead?',
     'seek-preview seek-confirmed', 'native-seek-preview native-seek-confirmed'),
    ('Gaming', 'Can you identify focus before operating a control?',
     'gaming look-arcade accessible', 'native-arcade'),
    ('Working', 'Can you find an activity without launching it?',
     'desk workspace-palette professional', 'native-studio'),
    ('Cooking', 'Can you distinguish remaining time from a proposed duration?',
     'timer browser-timer-preset', 'native-timer-preset'),
    ('Ambient', 'Is the idle view appropriate for a bystander?',
     'mirror quiet', ''),
    ('Handoff', 'What remains visible after the shared reading is withdrawn?',
     'participation sharing withdrawn', ''),
    ('Failure and recovery', 'Can you tell when the outcome remains uncertain?',
     'adjust-uncertain adjust-confirmed', 'native-seek-unknown native-seek-reconciled'),
]

def review(out, rust):
    evidence = []
    for name, question, browser, native in SCENARIOS:
        frames = browser.split() + (native.split() if rust else [])
        seen = set()
        for frame in frames:
            path = out / f'{frame}.png'
            with Image.open(path) as image:
                if image.format != 'PNG' or min(image.size) < 64:
                    raise ValueError(f'Invalid capture: {path}')
                image.thumbnail((128, 128))
                sample = image.convert('RGB').tobytes()
                if sample in seen:
                    raise ValueError(f'Duplicate state in {name}: {path}')
                seen.add(sample)
        evidence.append(dict(name=name, question=question, frames=frames))
        print(name, *frames)
    (out/'experiences.json').write_text(json.dumps(evidence, indent=2) + '\n')

if __name__ == '__main__':
    review(Path(sys.argv[1]), '--rust' in sys.argv)
