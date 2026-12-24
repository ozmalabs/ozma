"""Wasmtime resource controls for the owned no-import reducer."""

import json
from pathlib import Path
import subprocess
import wasmtime as wt


def main():
    config = wt.Config()
    config.consume_fuel = True
    config.epoch_interruption = True
    engine = wt.Engine(config)
    module = wt.Module.from_file(engine, 'build/reducer.wasm')
    if module.imports:
        raise ValueError('fixture must be self-contained')
    payload = Path('input.txt').read_bytes()
    reference = subprocess.check_output(['./build/reducer-native', 'input.txt'], timeout=5)
    limit = 4 * 1024 * 1024

    def attempt(fuel, deadline):
        with wt.Store(engine) as store:
            store.set_limits(memory_size=limit, instances=1, memories=1)
            store.set_fuel(10_000_000)
            store.set_epoch_deadline(1)
            exports = wt.Instance(store, module, []).exports(store)
            memory = exports['memory']
            if len(payload) > exports['input_cap'](store):
                raise ValueError('fixture too large')
            memory.write(store, payload, exports['input_ptr'](store))
            offset = exports['output_ptr'](store)
            store.set_fuel(fuel)
            store.set_epoch_deadline(deadline)
            length = exports['run'](store, len(payload))
            if length != len(reference) or memory.read(store, offset, offset + length) != reference:
                raise AssertionError('wrong result')
            size = memory.data_len(store)
            try:
                memory.grow(store, limit // 65536)
            except wt.WasmtimeError:
                if memory.data_len(store) != size:
                    raise AssertionError('failed growth changed size')
            else:
                raise AssertionError('memory limit ignored')
            return dict(linear_bytes=size, fuel_used=fuel-store.get_fuel())

    result = {'cap_bytes': limit, 'input_bytes': len(payload), 'output_bytes': len(reference)}
    for kind, fuel, deadline, reason in [('fuel', 1, 1, 'fuel'), ('epoch', 10000000, 0, 'interrupt')]:
        try:
            attempt(fuel, deadline)
        except wt.Trap as error:
            if reason not in str(error).lower():
                raise
            result[kind] = 'trapped'
        else:
            raise AssertionError('expected trap')
        result[kind + '_recovery'] = attempt(10000000, 1)
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
