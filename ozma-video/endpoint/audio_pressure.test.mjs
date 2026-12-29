import test from 'node:test';
import assert from 'node:assert/strict';
import {audioPressure} from './resources.js';

test('predict rising interval cost before expiry, hold and reset',()=>{
  const predict=audioPressure();
  const s={micWorkerPressure:0,micWorkletPressure:0,micQueueDrops:0};
  const update=(n,t)=>{
    for(const stage of ['Capture','PcmQueue','Encode','PacketQueue','TransportAdmission','TransportWrite']){
      s[`mic${stage}Samples`]=n;s[`mic${stage}TotalMs`]=stage==='Capture'?t:0;
    }
  };
  update(0,0);assert.equal(predict(s,0),0);
  update(2,40);assert.equal(predict(s,50),0);
  update(4,140);assert.equal(predict(s,100),2);
  for(let i=1;i<=10;i++){
    update(4+2*i,140+40*i);assert.equal(predict(s,100+i*50),i===10?0:2);
  }
  s.micWorkerPressure++;assert.equal(predict(s,650),1);
  s.micQueueDrops++;assert.equal(predict(s,700),2);
  update(0,0);assert.equal(predict(s,750),0);
});
