// Отправить боту сообщение от имени хозяина через MindServer Mindcraft (как будто он написал в чат).
// Запуск: node say_to_bot.mjs "текст"   (BOT_NAME, BOT_OWNER, MINDSERVER — по желанию)
import { io } from '/Users/dmitriy/mindcraft/node_modules/socket.io-client/build/esm-debug/index.js';
const bot = process.env.BOT_NAME || 'Aleks';
const owner = process.env.BOT_OWNER || 'Unk1nd77';
const s = io(process.env.MINDSERVER || 'http://localhost:8091');
s.on('connect', () => {
  s.emit('send-message', bot, { from: owner, message: process.argv[2] });
  setTimeout(() => process.exit(0), 800);
});
setTimeout(() => process.exit(1), 10000);
