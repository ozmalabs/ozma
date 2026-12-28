"""Prepare bounded SDR artwork for an already admitted Display activity."""
import base64
from dataclasses import dataclass
from io import BytesIO
import json

from PIL import Image, ImageOps

if __package__:
    from .ozma_media import MediaId, OzmaMedia
else:
    from ozma_media import MediaId, OzmaMedia


@dataclass(frozen=True)
class Artwork:
    role: str
    content: bytes


def _preview(data, role):
    # Hosts supply a local SDR rendition. Never interpret a URL or locator.
    if type(data) is not bytes or not 0 < len(data) <= 4 * 1024**2:
        return None
    try:
        with Image.open(BytesIO(data), formats=('PNG', 'JPEG')) as image:
            if (image.width * image.height > 8_000_000 or image.mode != 'RGB'
                    or getattr(image, 'is_animated', False) or image.info.get('icc_profile')
                    or image.info.get('transparency') is not None):
                return None
            if image.format == 'PNG' and (data[24] != 8 or b'cICP' in data):
                return None
            image = ImageOps.exif_transpose(image)
            image.thumbnail((640 if role == 'backdrop' else 360, 360), Image.Resampling.LANCZOS)
            # Fresh pixels strip EXIF, comments, embedded profiles and provider identifiers.
            image = Image.frombytes('RGB', image.size, image.tobytes())
            for _ in range(4):
                out = BytesIO()
                image.save(out, format='PNG')
                if out.tell() <= 256 * 1024:
                    break
                image = image.resize((max(1,image.width*3//4),max(1,image.height*3//4)), Image.Resampling.LANCZOS)
            else:
                return None
            swatches = image.resize((32, 18)).quantize(colors=8).convert('RGB').getcolors()
            # Prefer a common colourful midtone over black letterboxing or white type.
            def score(sample):
                count, rgb = sample
                return count**0.5 * (max(rgb)-min(rgb)+12) * (1-abs(sum(rgb)/765-.5))
            rgb = max(swatches, key=score)[1]
            return 'data:image/png;base64,' + base64.b64encode(out.getvalue()).decode('ascii'), '#%02x%02x%02x' % rgb
    except (OSError, ValueError, SyntaxError, Image.DecompressionBombError):
        return None


def feature_media(view, resolve, *, roles=('backdrop','cover','poster','thumbnail')):
    """Select from a viewer-filtered OzmaMedia view. Resolve only admitted targets.

    resolve(subject, target) must independently check current asset access and
    return Artwork or None. Never forward the catalogue document to Display.
    """
    if not view:
        return None
    subject = MediaId(**view['identity'])
    allowed = {'backdrop','cover','poster','thumbnail'}
    preference = [r for r in roles if r in allowed]
    if not preference:
        return None
    candidates = {}
    seen = set()
    for link in view['associations']:
        if link['kind'] != 'artwork':
            continue
        target = MediaId(**link['target'])
        if target in seen or target.kind != 'image':
            continue
        if len(seen) >= 12:
            break
        seen.add(target)
        try:
            asset = resolve(subject, target)
        except (OSError, LookupError):
            continue
        if not isinstance(asset, Artwork) or asset.role not in preference or asset.role in candidates:
            continue
        preview = _preview(asset.content, asset.role)
        if preview:
            candidates[asset.role] = preview
            if asset.role == preference[0]:
                break
    for role in preference:
        if role in candidates:
            image, accent = candidates[role]
            parts = []
            for kind in ('year','genre'):
                value = next((m['value'] for m in view['metadata'] if m['kind']==kind), None)
                if value:
                    parts.append(' '.join(str(value).split())[:28])
            return dict(artwork=image, accent=accent, role=role, caption=' · '.join(parts))
    return None


def catalogue_features(index, repository, scope, subjects, read_asset, *,
                       roles=('backdrop','cover','poster','thumbnail')):
    """Build a per-viewer resolver. The host owns both the scope and byte grant.

    read_asset(scope, subject, image) may return approved SDR bytes or None.
    Check link revisions again after loading to catch concurrent revocations.
    """
    def resolve(key):
        subject = subjects.get(key)
        if subject is None:
            return None
        links = repository.links(scope,subject)
        links = [link for role in roles for link in links if link.role == role]
        if not links:
            return None
        view = OzmaMedia.from_index(index,scope,subject,associations=[link.association for link in links])
        by_target = {}
        for link in links:
            by_target.setdefault(link.association.target,link)

        def load(source,target):
            link = by_target[target]
            data = read_asset(scope,source,target)
            if not data or link not in repository.links(scope,subject):
                return None
            return Artwork(link.role.value,data)
        return feature_media(view,load,roles=roles)
    return resolve


def catalogue_chapters(index, repository, scope):
    """Resolve only chapter names for the exact observed media timeline."""
    def chapters(subject, duration):
        output = []
        for cue in repository.timeline(scope,subject):
            if cue.kind != 'chapter' or cue.end_ms > duration * 1000:
                continue
            row = index.get_catalog_item(scope,cue.target.source,cue.target.id)
            if not row or row['media_type'] != cue.target.kind:
                continue
            title = ' '.join(str(row['metadata'].get('Name') or row['title']).split())[:64]
            if title:
                output.append(dict(start_ms=cue.start_ms,end_ms=cue.end_ms,title=title))
            if len(output) == 64:
                break
        return output
    return chapters


def attach_media(definition, bound, resolve):
    """Run only for visible, bound activities; keep headroom below 1 MiB."""
    composition = definition.get('meta',{}).get('ozma_ir',{}).get('composition',{})
    if composition.get('mode') != 'feature' or composition.get('artwork') is False:
        return
    remaining = 960 * 1024 - len(json.dumps(definition).encode())
    media = {}
    start = definition['layout'].get('start_action_id')
    for number, key in sorted(bound.items(), key=lambda pair: pair[0] != start):
        if remaining < 512 or len(media) >= 8:
            break
        entry = resolve(key)
        if not entry:
            continue
        size = len(json.dumps(entry).encode()) + 32
        if size <= remaining:
            media[str(number)] = entry
            remaining -= size
    if media:
        composition['media'] = media
