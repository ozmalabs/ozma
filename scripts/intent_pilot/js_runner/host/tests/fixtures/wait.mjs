console.log(`READY ${process.pid}`);
process.stdin.resume();
process.stdin.on('data', () => process.exit(0));
