"""Local wake-word capture and a restricted SSH endpoint for Ozma voice."""

import argparse
import asyncio
import io
from pathlib import Path
import subprocess
import sys
import wave


RATE = 16000
CHUNK = 960  # 30 ms of 16-bit mono audio
MAX_FRAMES = 300


def wav(chunks):
    output = io.BytesIO()
    with wave.open(output, 'wb') as audio:
        audio.setparams((1, 2, RATE, 0, 'NONE', 'not compressed'))
        audio.writeframes(b''.join(chunks))
    return output.getvalue()


def command_audio(stream, vad):
    frames = []
    silence = 0
    voiced = 0
    for index in range(MAX_FRAMES):
        chunk = stream.read(CHUNK)
        if len(chunk) != CHUNK:
            raise OSError('Microphone stream ended')
        frames.append(chunk)
        if vad.is_speech(chunk, RATE):
            voiced += 1
            silence = 0
        else:
            silence += 1
        if (voiced >= 4 and silence >= 25) or (voiced < 4 and index >= 82):
            break
    return wav(frames) if voiced >= 4 else None


def listen(args):
    from pocketsphinx import Decoder
    from webrtcvad import Vad

    decoder = Decoder(keyphrase=args.wakeword, kws_threshold=args.threshold, loglevel='ERROR')
    vad = Vad(2)
    capture = ['pw-record', '--target', args.source, '--rate', str(RATE), '--channels', '1',
               '--format', 's16', '--raw', '-']
    while True:
        with subprocess.Popen(capture, stdout=subprocess.PIPE) as recorder:
            try:
                decoder.start_utt()
                while not decoder.hyp():
                    chunk = recorder.stdout.read(CHUNK)
                    if len(chunk) != CHUNK:
                        raise OSError('Microphone stream ended')
                    decoder.process_raw(chunk, False, False)
                decoder.end_utt()
                print('Wake word detected; listening for a command.', flush=True)
                audio = command_audio(recorder.stdout, vad)
            finally:
                recorder.terminate()
        if not audio:
            continue
        try:
            ssh = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5']
            if args.ssh_config:
                ssh.extend(['-F', args.ssh_config])
            result = subprocess.run([*ssh, args.receiver], input=audio, stdout=subprocess.PIPE,
                                    check=True, timeout=45)
            with wave.open(io.BytesIO(result.stdout)) as reply:
                if reply.getnframes() == 0:
                    raise ValueError('Empty reply')
            subprocess.run(['pw-play', '--target', args.sink, '-'], input=result.stdout,
                           check=True, timeout=30)
            print('Played Ozma reply.', flush=True)
        except (OSError, subprocess.SubprocessError, ValueError, wave.Error, EOFError):
            print('Ozma reply unavailable.', file=sys.stderr, flush=True)


async def receive(config_file):
    from controller.voice_speech import synthesize
    from controller.voice_terminal import MAX_WAV_BYTES, VoiceConfig, run_turn

    config = VoiceConfig.model_validate_json(config_file.read_text())
    audio = sys.stdin.buffer.read(MAX_WAV_BYTES + 1)
    if len(audio) > MAX_WAV_BYTES:
        raise ValueError('Recording too large')
    with wave.open(io.BytesIO(audio)) as recording:
        frames = recording.getnframes()
        if ((recording.getnchannels(), recording.getsampwidth(), recording.getframerate()) != (1, 2, RATE)
                or not 0 < frames <= MAX_FRAMES * CHUNK // 2 or len(recording.readframes(frames)) != 2 * frames):
            raise ValueError('Invalid satellite recording')
    reply = await run_turn(config, audio, '', None)
    sys.stdout.buffer.write(await synthesize(reply, host=config.piper_host, port=config.piper_port,
                                            voice=config.piper_voice))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest='mode', required=True)
    receiver = modes.add_parser('receive')
    receiver.add_argument('config', type=Path)
    satellite = modes.add_parser('listen')
    satellite.add_argument('--wakeword', default='wizard')
    satellite.add_argument('--threshold', type=float, default=1e-20)
    satellite.add_argument('--source', required=True)
    satellite.add_argument('--sink', required=True)
    satellite.add_argument('--receiver', required=True)
    satellite.add_argument('--ssh-config', type=Path)
    args = parser.parse_args()
    if args.mode == 'receive':
        asyncio.run(asyncio.wait_for(receive(args.config), timeout=40))
    else:
        listen(args)


if __name__ == '__main__':
    main()
