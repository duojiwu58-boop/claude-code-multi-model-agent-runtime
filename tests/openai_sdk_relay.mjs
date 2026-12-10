/**
 * End-to-end verification of claude-bridge release binary using:
 *   1. Official OpenAI JS SDK (Chat, Responses, Background Responses, 429, SSE failure & mid-stream abort)
 *   2. WebSocket (/v1/responses via ResponsesWS, /v1/realtime via OpenAIRealtimeWS & native OpenAIRealtimeWebSocket)
 *   3. Claude Messages protocol fixture (/v1/messages & /v1/messages/count_tokens) on both Chat and Responses profiles
 *
 * Usage:
 *   NODE_PATH=<path-to-node_modules> node tests/openai_sdk_relay.mjs <path-to-claude-bridge.exe>
 *   Set CLAUDE_CODE_EXE to also exercise a real Claude Code client and its Read tool.
 */
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { execFile, spawn } from 'node:child_process';
import { promisify } from 'node:util';

const require = createRequire(import.meta.url);
const OpenAI = require('openai').default;
const openaiPkg = JSON.parse(
  fs.readFileSync(path.join(path.dirname(require.resolve('openai')), 'package.json'), 'utf8')
);
const { OpenAIRealtimeWS } = require('openai/realtime/ws');
const { OpenAIRealtimeWebSocket } = require('openai/realtime/websocket');
const { ResponsesWS } = require('openai/resources/responses/ws');
const { WebSocketServer } = require('ws');
const wsPkg = JSON.parse(
  fs.readFileSync(path.join(path.dirname(require.resolve('ws')), 'package.json'), 'utf8')
);

const LOCAL_TOKEN = 'openai-sdk-e2e-local-secret-token-0123456789abcdef';
const PROVIDER_KEY = 'sk-upstream-deterministic-fixture-key-9876543210';

function parseSseEvents(rawText) {
  const events = [];
  let eventName = '';
  let dataLines = [];
  for (const rawLine of rawText.split('\n')) {
    const line = rawLine.replace(/\r$/, '');
    if (line === '') {
      if (dataLines.length > 0) {
        const joined = dataLines.join('\n');
        let parsed = joined;
        try {
          parsed = JSON.parse(joined);
        } catch {}
        events.push({ event: eventName, data: parsed });
        dataLines = [];
      }
      eventName = '';
      continue;
    }
    if (line.startsWith('event:')) {
      eventName = line.slice(6).trim();
    } else if (line.startsWith('data:')) {
      dataLines.push(line.slice(5).replace(/^ /, ''));
    }
  }
  if (dataLines.length > 0) {
    const joined = dataLines.join('\n');
    let parsed = joined;
    try {
      parsed = JSON.parse(joined);
    } catch {}
    events.push({ event: eventName, data: parsed });
  }
  return events;
}

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

function createGate() {
  let release;
  const promise = new Promise((res) => {
    release = res;
  });
  return { promise, release };
}

async function startMockUpstream() {
  const seenHttp = [];
  const seenWs = [];
  const backgroundStore = new Map();
  let chatStreamGate = null;
  let respStreamGate = null;

  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const rawBody = Buffer.concat(chunks);
    let jsonBody = null;
    try {
      jsonBody = rawBody.length ? JSON.parse(rawBody.toString('utf8')) : null;
    } catch {}
    seenHttp.push({
      method: req.method,
      url: req.url,
      headers: { ...req.headers },
      rawBody: rawBody.toString('utf8'),
      jsonBody,
    });

    // Ensure local bridge token NEVER leaks to upstream HTTP.
    assert.ok(
      !JSON.stringify(req.headers).includes(LOCAL_TOKEN),
      'Local auth token leaked into upstream HTTP headers!'
    );
    assert.equal(req.headers['authorization'], `Bearer ${PROVIDER_KEY}`);

    const urlObj = new URL(req.url, 'http://127.0.0.1');
    const pathname = urlObj.pathname;

    if (['/v1/chat/completions', '/v1/responses'].includes(pathname) &&
        jsonBody?.stream && rawBody.includes('BRIDGE_CLI_READ_FIXTURE')) {
      const chat = pathname === '/v1/chat/completions';
      const hasResult = chat ? jsonBody.messages.some(m => m.role === 'tool')
        : jsonBody.input.some(i => i.type === 'function_call_output');
      if (!hasResult) {
        const args = [0, 1].map(i => JSON.stringify({ file_path: `probe-${i}.txt` }));
        res.writeHead(200, { 'Content-Type': 'text/event-stream' });
        if (chat) {
          const starts = args.map((_, index) => ({
            index, id: `call_read_${index}`, type: 'function', function: { name: 'Read', arguments: '{"file_path":' },
          }));
          const tails = args.map((argsJson, index) => ({
            index, function: { arguments: argsJson.slice('{"file_path":'.length) },
          })).reverse();
          for (const [tool_calls, finish_reason] of [[starts, null], [tails, 'tool_calls']]) {
            res.write(`data: ${JSON.stringify({ choices: [{ index: 0, delta: { tool_calls }, finish_reason }] })}\n\n`);
          }
          res.end('data: [DONE]\n\n');
        } else {
          const items = args.map((_, i) => ({
            type: 'function_call', id: `fc_read_${i}`, call_id: `call_read_${i}`, name: 'Read', arguments: '',
          }));
          for (const event of [
            ...items.map((item, i) => ({ type: 'response.output_item.added', output_index: i, item })),
            // Some compatible upstreams provide arguments only on the completed item.
            ...items.map((item, i) => ({
              type: 'response.output_item.done', output_index: i, item: { ...item, arguments: args[i] },
            })),
            { type: 'response.completed', response: { status: 'completed' } },
          ]) res.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
          res.end();
        }
        return;
      }
    }

    // 429 rate-limit fidelity case
    if (jsonBody && JSON.stringify(jsonBody).includes('TRIGGER_429')) {
      res.writeHead(429, {
        'Content-Type': 'application/json',
        'x-request-id': 'req_up_429_fidelity',
        'retry-after': '17',
      });
      res.end(
        JSON.stringify({
          error: {
            message: 'Rate limit exceeded for gpt-4o',
            type: 'rate_limit_error',
            param: null,
            code: 'rate_limit_exceeded',
          },
        })
      );
      return;
    }

    // Native Chat Completions
    if (req.method === 'POST' && pathname === '/v1/chat/completions') {
      const promptStr = JSON.stringify(jsonBody);
      if (jsonBody?.stream) {
        if (promptStr.includes('CHAT_ABORT_MIDSTREAM')) {
          res.writeHead(200, {
            'Content-Type': 'text/event-stream',
            Connection: 'close',
          });
          res.write(
            'data: {"id":"chatcmpl_abort","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","content":"half"},"finish_reason":null}]}\n\n'
          );
          setTimeout(() => {
            res.socket?.destroy();
          }, 30);
          return;
        }
        if (promptStr.includes('CHAT_INTERLEAVED_TOOLS')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          const frames = [
            {
              id: 'chatcmpl_tools',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'gpt-4o',
              choices: [
                {
                  index: 0,
                  delta: {
                    role: 'assistant',
                    tool_calls: [
                      {
                        index: 0,
                        id: 'call_alpha',
                        type: 'function',
                        function: { name: 'get_weather', arguments: '{"city":"' },
                      },
                    ],
                  },
                  finish_reason: null,
                },
              ],
            },
            {
              id: 'chatcmpl_tools',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'gpt-4o',
              choices: [
                {
                  index: 0,
                  delta: {
                    tool_calls: [
                      {
                        index: 1,
                        id: 'call_beta',
                        type: 'function',
                        function: { name: 'get_time', arguments: '{"tz":"' },
                      },
                    ],
                  },
                  finish_reason: null,
                },
              ],
            },
            {
              id: 'chatcmpl_tools',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'gpt-4o',
              choices: [
                {
                  index: 0,
                  delta: {
                    tool_calls: [{ index: 0, function: { arguments: '上海"}' } }],
                  },
                  finish_reason: null,
                },
              ],
            },
            {
              id: 'chatcmpl_tools',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'gpt-4o',
              choices: [
                {
                  index: 0,
                  delta: {
                    tool_calls: [{ index: 1, function: { arguments: 'UTC"}' } }],
                  },
                  finish_reason: 'tool_calls',
                },
              ],
            },
            {
              id: 'chatcmpl_tools',
              object: 'chat.completion.chunk',
              created: 1,
              model: 'gpt-4o',
              choices: [],
              usage: { prompt_tokens: 41, completion_tokens: 23, total_tokens: 64 },
            },
          ];
          for (const frame of frames) {
            res.write(`data: ${JSON.stringify(frame)}\n\n`);
          }
          res.write('data: [DONE]\n\n');
          res.end();
          return;
        }
        const hasToolMsg = jsonBody?.messages?.some((m) => m.role === 'tool');
        if (promptStr.includes('CHAT_CLAUDE_STREAM_TURN1') && !hasToolMsg) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          const utf8Line = Buffer.from(
            'data: {"id":"chatcmpl_c1","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","content":"你好"},"finish_reason":null}]}\n\n',
            'utf8'
          );
          const idx = utf8Line.indexOf(0xe4) + 1;
          res.write(utf8Line.subarray(0, idx));
          res.write(utf8Line.subarray(idx));
          res.write(
            'data: {"id":"chatcmpl_c1","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_c1","type":"function","function":{"name":"lookup","arguments":"{\\"q\\":"}}]}}]}\n\n'
          );
          res.write(
            'data: {"id":"chatcmpl_c1","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\\"ok\\"}"}}]},"finish_reason":"tool_calls"}]}\n\n'
          );
          res.write(
            'data: {"id":"chatcmpl_c1","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":20,"completion_tokens":10,"total_tokens":30}}\n\n'
          );
          res.write('data: [DONE]\n\n');
          res.end();
          return;
        }
        if (promptStr.includes('CHAT_CLAUDE_STREAM_TURN2') || jsonBody?.messages?.some((m) => m.role === 'tool')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          res.write(
            'data: {"id":"chatcmpl_c2","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","content":"Final chat streamed answer."},"finish_reason":"stop"}]}\n\n'
          );
          res.write(
            'data: {"id":"chatcmpl_c2","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":35,"completion_tokens":8,"total_tokens":43}}\n\n'
          );
          res.write('data: [DONE]\n\n');
          res.end();
          return;
        }

        // Incremental streaming test: send chunk 1, wait on gate, then send chunk 2 + usage + [DONE]
        res.writeHead(200, { 'Content-Type': 'text/event-stream' });
        res.write(
          'data: {"id":"chatcmpl_inc","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","content":"first-"},"finish_reason":null}]}\n\n'
        );
        if (chatStreamGate) {
          await chatStreamGate.promise;
        }
        res.write(
          'data: {"id":"chatcmpl_inc","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"content":"second"},"finish_reason":"stop"}]}\n\n'
        );
        res.write(
          'data: {"id":"chatcmpl_inc","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}\n\n'
        );
        res.write('data: [DONE]\n\n');
        res.end();
        return;
      }

      // Non-streaming Chat
      const hasTool = jsonBody?.messages?.some((m) => m.role === 'tool');
      if (promptStr.includes('CHAT_CLAUDE_NONSTREAM') && !hasTool) {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            id: 'chatcmpl_ns_t1',
            object: 'chat.completion',
            created: 1,
            model: 'gpt-4o',
            choices: [
              {
                index: 0,
                message: {
                  role: 'assistant',
                  content: null,
                  tool_calls: [
                    {
                      id: 'call_ns_1',
                      type: 'function',
                      function: { name: 'lookup', arguments: '{"q":"sky"}' },
                    },
                  ],
                },
                finish_reason: 'tool_calls',
              },
            ],
            usage: { prompt_tokens: 15, completion_tokens: 9, total_tokens: 24 },
          })
        );
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          id: hasTool ? 'chatcmpl_tool_done' : 'chatcmpl_plain',
          object: 'chat.completion',
          created: 1,
          model: jsonBody?.model || 'gpt-4o',
          choices: [
            {
              index: 0,
              message: {
                role: 'assistant',
                content: hasTool ? 'Tool result consumed: 22C UTC' : 'Hello from chat',
              },
              finish_reason: 'stop',
            },
          ],
          usage: { prompt_tokens: 12, completion_tokens: 6, total_tokens: 18 },
          vendor_unknown_field: 'preserved-verbatim',
        })
      );
      return;
    }

    // Native Responses input_tokens
    if (req.method === 'POST' && pathname === '/v1/responses/input_tokens') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ object: 'response.input_tokens', input_tokens: 246 }));
      return;
    }

    // Background Responses retrieve & cancel
    if (req.method === 'GET' && pathname.startsWith('/v1/responses/')) {
      const id = pathname.slice('/v1/responses/'.length);
      const item = backgroundStore.get(id);
      if (!item) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { message: 'Not found' } }));
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(item));
      return;
    }
    if (req.method === 'POST' && pathname.startsWith('/v1/responses/') && pathname.endsWith('/cancel')) {
      const id = pathname.slice('/v1/responses/'.length, -'/cancel'.length);
      const item = backgroundStore.get(id);
      if (!item) {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: { message: 'Not found' } }));
        return;
      }
      item.status = 'cancelled';
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(item));
      return;
    }

    // Native Responses create
    if (req.method === 'POST' && pathname === '/v1/responses') {
      const promptStr = JSON.stringify(jsonBody);
      if (jsonBody?.background) {
        const bg = {
          id: 'resp_bg_001',
          object: 'response',
          created_at: 1700000000,
          status: 'queued',
          model: jsonBody.model || 'gpt-5',
          background: true,
          output: [],
          error: null,
          incomplete_details: null,
          usage: null,
        };
        backgroundStore.set(bg.id, bg);
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(bg));
        return;
      }

      if (jsonBody?.stream) {
        if (promptStr.includes('RESP_SSE_FAILED')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          res.write(
            'event: response.created\ndata: {"type":"response.created","sequence_number":0,"response":{"id":"resp_fail_1","object":"response","status":"in_progress","output":[]}}\n\n'
          );
          res.write(
            'event: response.failed\ndata: {"type":"response.failed","sequence_number":1,"response":{"id":"resp_fail_1","object":"response","status":"failed","error":{"code":"server_error","message":"deterministic sse failure"},"output":[]}}\n\n'
          );
          res.end();
          return;
        }
        if (promptStr.includes('RESP_ABORT_MIDSTREAM')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream', Connection: 'close' });
          res.write(
            'event: response.created\ndata: {"type":"response.created","sequence_number":0,"response":{"id":"resp_abort","object":"response","status":"in_progress","output":[]}}\n\n'
          );
          res.write(
            'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","sequence_number":1,"item_id":"msg_1","output_index":0,"content_index":0,"delta":"cut-off"}\n\n'
          );
          setTimeout(() => {
            res.socket?.destroy();
          }, 30);
          return;
        }
        const hasFnOutputStream =
          Array.isArray(jsonBody?.input) && jsonBody.input.some((i) => i.type === 'function_call_output');
        if (promptStr.includes('RESP_CLAUDE_STREAM_TURN1') && !hasFnOutputStream) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          res.write(
            'event: response.created\ndata: {"type":"response.created","response":{"id":"resp_cs1","object":"response","status":"in_progress","output":[]}}\n\n'
          );
          const utf8Buf = Buffer.from(
            'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"桥梁"}\n\n',
            'utf8'
          );
          const cut = utf8Buf.indexOf(0xe6) + 2;
          res.write(utf8Buf.subarray(0, cut));
          res.write(utf8Buf.subarray(cut));
          res.write(
            'event: response.output_text.done\ndata: {"type":"response.output_text.done","output_index":0,"content_index":0}\n\n'
          );
          res.write(
            'event: response.output_item.added\ndata: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_s1","call_id":"call_rs_1","name":"lookup","arguments":""}}\n\n'
          );
          res.write(
            'event: response.function_call_arguments.delta\ndata: {"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\\"q\\":\\"ok\\"}"}\n\n'
          );
          res.write(
            'event: response.function_call_arguments.done\ndata: {"type":"response.function_call_arguments.done","output_index":1,"arguments":"{\\"q\\":\\"ok\\"}"}\n\n'
          );
          res.write(
            'event: response.completed\ndata: {"type":"response.completed","response":{"id":"resp_cs1","object":"response","status":"completed","output":[],"usage":{"input_tokens":28,"output_tokens":14,"total_tokens":42}}}\n\n'
          );
          res.end();
          return;
        }
        if (Array.isArray(jsonBody?.input) && jsonBody.input.some((i) => i.type === 'function_call_output')) {
          res.writeHead(200, { 'Content-Type': 'text/event-stream' });
          res.write(
            'event: response.created\ndata: {"type":"response.created","response":{"id":"resp_cs2","object":"response","status":"in_progress","output":[]}}\n\n'
          );
          res.write(
            'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"Final responses streamed answer."}\n\n'
          );
          res.write(
            'event: response.output_text.done\ndata: {"type":"response.output_text.done","output_index":0,"content_index":0}\n\n'
          );
          res.write(
            'event: response.completed\ndata: {"type":"response.completed","response":{"id":"resp_cs2","object":"response","status":"completed","output":[],"usage":{"input_tokens":50,"output_tokens":9,"total_tokens":59}}}\n\n'
          );
          res.end();
          return;
        }

        // Incremental Responses streaming + unknown custom SSE event preservation
        res.writeHead(200, { 'Content-Type': 'text/event-stream' });
        res.write(
          'event: response.created\ndata: {"type":"response.created","sequence_number":0,"response":{"id":"resp_inc_1","object":"response","status":"in_progress","output":[]}}\n\n'
        );
        res.write(
          'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","sequence_number":1,"item_id":"msg_1","output_index":0,"content_index":0,"delta":"alpha-"}\n\n'
        );
        if (respStreamGate) {
          await respStreamGate.promise;
        }
        res.write(
          'event: vendor.custom_progress\ndata: {"type":"vendor.custom_progress","sequence_number":2,"custom_flag":true}\n\n'
        );
        res.write(
          'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","sequence_number":3,"item_id":"msg_1","output_index":0,"content_index":0,"delta":"omega"}\n\n'
        );
        res.write(
          'event: response.completed\ndata: {"type":"response.completed","sequence_number":4,"response":{"id":"resp_inc_1","object":"response","status":"completed","model":"gpt-5","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"alpha-omega","annotations":[]}]}],"usage":{"input_tokens":19,"output_tokens":9,"total_tokens":28}}}\n\n'
        );
        res.end();
        return;
      }

      // Non-streaming Responses
      const hasFnOutput =
        Array.isArray(jsonBody?.input) &&
        jsonBody.input.some((item) => item.type === 'function_call_output');
      if (promptStr.includes('RESP_FN_ROUNDTRIP_TURN1') && !hasFnOutput) {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            id: 'resp_rt_1',
            object: 'response',
            created_at: 1700000001,
            status: 'completed',
            model: jsonBody?.model || 'gpt-5',
            error: null,
            incomplete_details: null,
            output: [
              {
                type: 'function_call',
                id: 'fc_rt_1',
                call_id: 'call_rt_999',
                name: 'lookup_price',
                arguments: '{"sku":"A1"}',
                status: 'completed',
              },
            ],
            usage: { input_tokens: 30, output_tokens: 12, total_tokens: 42 },
          })
        );
        return;
      }
      if (hasFnOutput) {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            id: 'resp_rt_2',
            object: 'response',
            created_at: 1700000002,
            status: 'completed',
            model: jsonBody?.model || 'gpt-5',
            previous_response_id: jsonBody?.previous_response_id ?? null,
            error: null,
            incomplete_details: null,
            output: [
              {
                type: 'message',
                id: 'msg_rt_2',
                role: 'assistant',
                status: 'completed',
                content: [
                  {
                    type: 'output_text',
                    text: '{"sku":"A1","price":99}',
                    annotations: [],
                  },
                ],
              },
            ],
            usage: { input_tokens: 48, output_tokens: 16, total_tokens: 64 },
          })
        );
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          id: 'resp_plain_1',
          object: 'response',
          created_at: 1700000000,
          status: 'completed',
          model: jsonBody?.model || 'gpt-5',
          error: null,
          incomplete_details: null,
          output: [
            {
              type: 'message',
              id: 'msg_plain_1',
              role: 'assistant',
              status: 'completed',
              content: [{ type: 'output_text', text: '{"ok":true}', annotations: [] }],
            },
          ],
          usage: { input_tokens: 21, output_tokens: 8, total_tokens: 29 },
          vendor_unknown_response_field: 'kept-by-byte-relay',
        })
      );
      return;
    }

    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ error: { message: `Unhandled mock path ${pathname}` } }));
  });

  // WebSocket server attached to the same HTTP upstream for /v1/responses and /v1/realtime
  const wss = new WebSocketServer({
    noServer: true,
    handleProtocols(protocols) {
      if (protocols.has('realtime')) return 'realtime';
      return false;
    },
  });

  server.on('upgrade', (req, socket, head) => {
    const rawHeadersStr = JSON.stringify(req.headers);
    assert.ok(
      !rawHeadersStr.includes(LOCAL_TOKEN),
      `Local bridge token leaked to upstream WebSocket upgrade headers: ${rawHeadersStr}`
    );
    assert.ok(
      !(req.headers['sec-websocket-protocol'] || '').includes('openai-insecure-api-key'),
      `Auth subprotocol was not stripped before upstream: ${req.headers['sec-websocket-protocol']}`
    );
    assert.equal(req.headers['authorization'], `Bearer ${PROVIDER_KEY}`);

    const record = {
      url: req.url,
      headers: { ...req.headers },
      receivedEvents: [],
      closeCode: null,
    };
    seenWs.push(record);

    wss.handleUpgrade(req, socket, head, (ws) => {
      const pathname = new URL(req.url, 'http://127.0.0.1').pathname;
      if (pathname === '/v1/realtime') {
        ws.send(JSON.stringify({ type: 'session.created', session: { id: 'sess_rt_1' } }));
      }
      ws.on('message', (data) => {
        const msg = JSON.parse(data.toString('utf8'));
        record.receivedEvents.push(msg);
        if (pathname === '/v1/responses' && msg.type === 'response.create') {
          ws.send(
            JSON.stringify({
              type: 'response.created',
              response: { id: 'resp_ws_1', object: 'response', status: 'in_progress', output: [] },
            })
          );
          ws.send(
            JSON.stringify({
              type: 'response.completed',
              response: {
                id: 'resp_ws_1',
                object: 'response',
                status: 'completed',
                output: [
                  {
                    type: 'message',
                    id: 'msg_ws_1',
                    role: 'assistant',
                    content: [{ type: 'output_text', text: 'ws-responses-ok' }],
                  },
                ],
                usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 },
              },
            })
          );
        } else if (pathname === '/v1/realtime' && msg.type === 'session.update') {
          ws.send(
            JSON.stringify({
              type: 'session.updated',
              session: { id: 'sess_rt_1', instructions: msg.session?.instructions || '' },
            })
          );
        }
      });
      ws.on('close', (code) => {
        record.closeCode = code;
      });
    });
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const port = server.address().port;
  return {
    port,
    seenHttp,
    seenWs,
    setChatStreamGate: (g) => {
      chatStreamGate = g;
    },
    setRespStreamGate: (g) => {
      respStreamGate = g;
    },
    close: () =>
      new Promise((resolve) => {
        wss.close(() => server.close(resolve));
      }),
  };
}

async function waitForHealth(bridgePort, proc) {
  for (let i = 0; i < 100; i++) {
    if (proc.exitCode !== null) {
      throw new Error(`Bridge exited prematurely with code ${proc.exitCode}`);
    }
    try {
      const r = await fetch(`http://127.0.0.1:${bridgePort}/health`);
      if (r.ok) return;
    } catch {}
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error('Bridge did not become healthy in time');
}

async function activateProfile(bridgePort, file) {
  const r = await fetch(`http://127.0.0.1:${bridgePort}/admin/active-profile`, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${LOCAL_TOKEN}`,
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({ file }),
  });
  assert.equal(r.status, 200, `Failed to activate ${file}`);
}

async function testClaudeCode(executable, bridgePort, upstream, tempDir) {
  const cwd = fs.mkdtempSync(path.join(tempDir, 'cli-'));
  const markers = [crypto.randomUUID(), crypto.randomUUID()];
  markers.forEach((marker, i) => fs.writeFileSync(path.join(cwd, `probe-${i}.txt`), marker));
  for (const [profile, endpoint, answer] of [
    ['openai-chat', '/v1/chat/completions', 'Final chat streamed answer.'],
    ['openai-responses', '/v1/responses', 'Final responses streamed answer.'],
  ]) {
    await activateProfile(bridgePort, profile + '.json');
    const start = upstream.seenHttp.length;
    const env = Object.fromEntries(Object.entries(process.env).filter(([name]) =>
      !/^(ANTHROPIC_|CLAUDE_|CLAUDECODE|DISABLE_|ENABLE_TOOL_SEARCH|MAX_THINKING_TOKENS)/i.test(name)));
    Object.assign(env, {
      ANTHROPIC_API_KEY: LOCAL_TOKEN, ANTHROPIC_BASE_URL: `http://127.0.0.1:${bridgePort}`,
      CLAUDE_CONFIG_DIR: path.join(tempDir, 'cli-config'), CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1',
      MAX_THINKING_TOKENS: '0',
    });
    const args = ['--bare', '--no-session-persistence', '--strict-mcp-config', '--model', 'sonnet',
      '--tools', 'Read', '--allowedTools', 'Read', '--output-format', 'json',
      '-p', 'BRIDGE_CLI_READ_FIXTURE. Read both probe files in this directory.'];
    const child = promisify(execFile)(executable, args, { cwd, env, windowsHide: true, timeout: 45000 });
    child.child.stdin.end();
    const { stdout } = await child;
    assert.equal(JSON.parse(stdout).result, answer);
    const turns = upstream.seenHttp.slice(start).filter(r => r.url === endpoint && r.rawBody.includes('BRIDGE_CLI_READ_FIXTURE'));
    assert.equal(turns.length, 2);
    for (const [index, marker] of markers.entries()) {
      const id = `call_read_${index}`;
      const result = profile === 'openai-chat'
        ? turns[1].jsonBody.messages.find(m => m.role === 'tool' && m.tool_call_id === id)?.content
        : turns[1].jsonBody.input.find(i => i.type === 'function_call_output' && i.call_id === id)?.output;
      assert.ok(JSON.stringify(result ?? '').includes(marker), `Incorrect Read result for ${id}`);
    }
    console.log(`PASS [Claude Code CLI -> ${profile}]: two parallel Read calls and final answer`);
  }
}

async function main() {
  const exePath = process.argv[2] ? path.resolve(process.argv[2]) : '';
  assert.ok(exePath && fs.existsSync(exePath), `Missing claude-bridge executable: ${exePath}`);
  console.log(`SDK versions: openai@${openaiPkg.version}, ws@${wsPkg.version}, node@${process.version}`);

  const upstream = await startMockUpstream();
  const bridgePort = await getFreePort();
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'openai-sdk-e2e-'));
  const providersDir = path.join(tempDir, 'providers');
  fs.mkdirSync(providersDir);

  fs.writeFileSync(
    path.join(providersDir, 'openai-chat.json'),
    JSON.stringify({
      name: 'Mock OpenAI Chat',
      protocol: 'openai-chat',
      model: 'gpt-4o',
      api_key: PROVIDER_KEY,
      base_url: `http://127.0.0.1:${upstream.port}/v1`,
    })
  );
  fs.writeFileSync(
    path.join(providersDir, 'openai-responses.json'),
    JSON.stringify({
      name: 'Mock OpenAI Responses',
      protocol: 'openai-responses',
      model: 'gpt-5',
      api_key: PROVIDER_KEY,
      base_url: `http://127.0.0.1:${upstream.port}/v1`,
    })
  );

  const env = { ...process.env };
  for (const k of Object.keys(env)) {
    if (k.startsWith('GEMINI_') || k.startsWith('CLAUDE_')) delete env[k];
  }
  Object.assign(env, {
    GEMINI_BRIDGE_LISTEN: `127.0.0.1:${bridgePort}`,
    GEMINI_BRIDGE_LOCAL_TOKEN: LOCAL_TOKEN,
    CLAUDE_SETTINGS_DIR: tempDir,
    CLAUDE_BRIDGE_PROVIDERS_DIR: providersDir,
    GEMINI_BRIDGE_STATE_FILE: path.join(tempDir, 'bridge-state.json'),
    RUST_LOG: 'claude_bridge=debug',
  });

  let bridgeLogs = '';
  const proc = spawn(exePath, [], { cwd: tempDir, env, windowsHide: true });
  proc.stdout.on('data', (d) => {
    bridgeLogs += d.toString('utf8');
  });
  proc.stderr.on('data', (d) => {
    bridgeLogs += d.toString('utf8');
  });

  try {
    await waitForHealth(bridgePort, proc);

    const client = new OpenAI({
      apiKey: LOCAL_TOKEN,
      baseURL: `http://127.0.0.1:${bridgePort}/v1`,
      maxRetries: 0,
    });

    // =========================================================================
    // 1. Official OpenAI JS SDK: Chat Completions
    // =========================================================================
    await activateProfile(bridgePort, 'openai-chat.json');

    // 1a. Non-streaming text + unknown fields preserved verbatim
    const chatRes = await client.chat.completions.create({
      model: 'gpt-4o',
      messages: [{ role: 'user', content: 'Say hello' }],
      extra_client_flag: 'keep-me',
    });
    assert.equal(chatRes.choices[0].message.content, 'Hello from chat');
    assert.equal(chatRes.vendor_unknown_field, 'preserved-verbatim');
    assert.equal(upstream.seenHttp.at(-1).jsonBody.extra_client_flag, 'keep-me');

    // 1b. Incremental streaming text: assert first event arrives BEFORE gate release!
    const chatGate = createGate();
    upstream.setChatStreamGate(chatGate);
    const chatStream = await client.chat.completions.create({
      model: 'gpt-4o',
      messages: [{ role: 'user', content: 'Stream incrementally' }],
      stream: true,
      stream_options: { include_usage: true },
    });
    let chatParts = [];
    let chatStreamUsage = null;
    let gateReleased = false;
    for await (const chunk of chatStream) {
      const content = chunk.choices?.[0]?.delta?.content;
      if (content) {
        chatParts.push(content);
        if (!gateReleased) {
          assert.equal(content, 'first-', 'First chunk must arrive before tail is released');
          gateReleased = true;
          chatGate.release();
        }
      }
      if (chunk.usage) chatStreamUsage = chunk.usage;
    }
    assert.ok(gateReleased, 'Incremental chat gate must have fired');
    assert.equal(chatParts.join(''), 'first-second');
    assert.equal(chatStreamUsage.prompt_tokens, 11);
    assert.equal(chatStreamUsage.completion_tokens, 7);
    upstream.setChatStreamGate(null);

    // 1c. Two interleaved tool_calls + trailing usage + [DONE] + tool result round-trip
    const toolStream = await client.chat.completions.create({
      model: 'gpt-4o',
      messages: [{ role: 'user', content: 'CHAT_INTERLEAVED_TOOLS' }],
      stream: true,
      stream_options: { include_usage: true },
    });
    const assembledTools = new Map();
    let toolUsage = null;
    for await (const chunk of toolStream) {
      if (chunk.usage) toolUsage = chunk.usage;
      for (const tc of chunk.choices?.[0]?.delta?.tool_calls || []) {
        const cur = assembledTools.get(tc.index) || { id: '', name: '', arguments: '' };
        if (tc.id) cur.id = tc.id;
        if (tc.function?.name) cur.name = tc.function.name;
        if (tc.function?.arguments) cur.arguments += tc.function.arguments;
        assembledTools.set(tc.index, cur);
      }
    }
    assert.equal(assembledTools.get(0).id, 'call_alpha');
    assert.deepEqual(JSON.parse(assembledTools.get(0).arguments), { city: '上海' });
    assert.equal(assembledTools.get(1).id, 'call_beta');
    assert.deepEqual(JSON.parse(assembledTools.get(1).arguments), { tz: 'UTC' });
    assert.equal(toolUsage.total_tokens, 64);

    // Tool result fill-back
    const toolFollowup = await client.chat.completions.create({
      model: 'gpt-4o',
      messages: [
        { role: 'user', content: 'CHAT_INTERLEAVED_TOOLS' },
        {
          role: 'assistant',
          content: null,
          tool_calls: [
            { id: 'call_alpha', type: 'function', function: { name: 'get_weather', arguments: '{"city":"上海"}' } },
            { id: 'call_beta', type: 'function', function: { name: 'get_time', arguments: '{"tz":"UTC"}' } },
          ],
        },
        { role: 'tool', tool_call_id: 'call_alpha', content: '22C' },
        { role: 'tool', tool_call_id: 'call_beta', content: 'UTC' },
      ],
    });
    assert.equal(toolFollowup.choices[0].message.content, 'Tool result consumed: 22C UTC');
    assert.equal(upstream.seenHttp.at(-1).jsonBody.messages[2].tool_call_id, 'call_alpha');

    // 1d. Chat mid-stream abort must NOT forge [DONE]
    const rawAbortRes = await fetch(`http://127.0.0.1:${bridgePort}/v1/chat/completions`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${LOCAL_TOKEN}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        model: 'gpt-4o',
        stream: true,
        messages: [{ role: 'user', content: 'CHAT_ABORT_MIDSTREAM' }],
      }),
    });
    let rawAbortText = '';
    try {
      rawAbortText = await rawAbortRes.text();
    } catch {
      // Expected socket/stream error on truncated upstream
    }
    assert.ok(!rawAbortText.includes('[DONE]'), 'Bridge forged [DONE] after mid-stream abort!');
    console.log('PASS [OpenAI JS SDK Chat]: non-stream, incremental stream, interleaved tools, tool round-trip, usage+[DONE], mid-stream abort');

    // =========================================================================
    // 2. Official OpenAI JS SDK: Responses + Background + 429 + SSE Failure/Abort
    // =========================================================================
    await activateProfile(bridgePort, 'openai-responses.json');

    // 2a. Non-streaming Responses + structured outputs + unknown field fidelity
    const respPlain = await client.responses.create({
      model: 'gpt-5',
      input: 'Return ok json',
      text: {
        format: {
          type: 'json_schema',
          name: 'ok_schema',
          strict: true,
          schema: {
            type: 'object',
            properties: { ok: { type: 'boolean' } },
            required: ['ok'],
            additionalProperties: false,
          },
        },
      },
      vendor_extra_param: 'round-trip-param',
    });
    assert.equal(respPlain.output_text, '{"ok":true}');
    assert.equal(respPlain.usage.input_tokens, 21);
    assert.equal(respPlain.usage.output_tokens, 8);
    assert.equal(respPlain.vendor_unknown_response_field, 'kept-by-byte-relay');
    assert.equal(upstream.seenHttp.at(-1).jsonBody.text.format.type, 'json_schema');
    assert.equal(upstream.seenHttp.at(-1).jsonBody.vendor_extra_param, 'round-trip-param');

    // 2b. Incremental Responses streaming + unknown SSE event preserved
    const respGate = createGate();
    upstream.setRespStreamGate(respGate);
    const respStream = await client.responses.create({
      model: 'gpt-5',
      input: 'Stream incrementally',
      stream: true,
    });
    let respDeltas = '';
    let sawCustomEvent = false;
    let respGateReleased = false;
    let respCompletedUsage = null;
    for await (const ev of respStream) {
      if (ev.type === 'response.output_text.delta') {
        respDeltas += ev.delta;
        if (!respGateReleased) {
          assert.equal(ev.delta, 'alpha-', 'First Responses delta must arrive before tail is released');
          respGateReleased = true;
          respGate.release();
        }
      } else if (ev.type === 'vendor.custom_progress') {
        sawCustomEvent = ev.custom_flag === true;
      } else if (ev.type === 'response.completed') {
        respCompletedUsage = ev.response.usage;
      }
    }
    assert.ok(respGateReleased);
    assert.equal(respDeltas, 'alpha-omega');
    assert.ok(sawCustomEvent, 'Unknown SSE event must pass through byte-for-byte');
    assert.equal(respCompletedUsage.total_tokens, 28);
    upstream.setRespStreamGate(null);

    // 2c. Two-turn function_call -> function_call_output with call_id, previous_response_id, structured output, usage
    const turn1 = await client.responses.create({
      model: 'gpt-5',
      input: 'RESP_FN_ROUNDTRIP_TURN1',
      tools: [
        {
          type: 'function',
          name: 'lookup_price',
          parameters: { type: 'object', properties: { sku: { type: 'string' } }, required: ['sku'] },
        },
      ],
    });
    assert.equal(turn1.id, 'resp_rt_1');
    assert.equal(turn1.output[0].type, 'function_call');
    assert.equal(turn1.output[0].call_id, 'call_rt_999');

    const turn2 = await client.responses.create({
      model: 'gpt-5',
      previous_response_id: turn1.id,
      input: [
        {
          type: 'function_call_output',
          call_id: turn1.output[0].call_id,
          output: '{"price":99}',
        },
      ],
      text: {
        format: {
          type: 'json_schema',
          name: 'price_result',
          strict: true,
          schema: {
            type: 'object',
            properties: { sku: { type: 'string' }, price: { type: 'number' } },
            required: ['sku', 'price'],
            additionalProperties: false,
          },
        },
      },
    });
    assert.equal(turn2.previous_response_id, 'resp_rt_1');
    assert.deepEqual(JSON.parse(turn2.output_text), { sku: 'A1', price: 99 });
    assert.equal(turn2.usage.input_tokens, 48);
    assert.equal(turn2.usage.output_tokens, 16);
    const seenTurn2 = upstream.seenHttp.at(-1).jsonBody;
    assert.equal(seenTurn2.previous_response_id, 'resp_rt_1');
    assert.equal(seenTurn2.input[0].call_id, 'call_rt_999');
    assert.equal(seenTurn2.text.format.name, 'price_result');

    // 2d. Background Responses create / retrieve / cancel
    const bgCreated = await client.responses.create({
      model: 'gpt-5',
      input: 'Long job',
      background: true,
    });
    assert.equal(bgCreated.id, 'resp_bg_001');
    assert.equal(bgCreated.status, 'queued');
    const bgRetrieved = await client.responses.retrieve(bgCreated.id);
    assert.equal(bgRetrieved.id, 'resp_bg_001');
    assert.equal(bgRetrieved.status, 'queued');
    const bgCancelled = await client.responses.cancel(bgCreated.id);
    assert.equal(bgCancelled.status, 'cancelled');

    // 2e. Upstream 429 error body, request ID, Retry-After fidelity
    let err429 = null;
    try {
      await client.responses.create({ model: 'gpt-5', input: 'TRIGGER_429' });
    } catch (e) {
      err429 = e;
    }
    assert.ok(err429, 'Expected 429 error');
    assert.equal(err429.status, 429);
    assert.equal(err429.requestID, 'req_up_429_fidelity');
    assert.equal(err429.headers.get('retry-after'), '17');
    assert.ok(err429.message.includes('Rate limit exceeded for gpt-4o'));

    // 2f. Responses SSE failure terminal state (response.failed) - no forged completion
    const failStream = await client.responses.create({
      model: 'gpt-5',
      input: 'RESP_SSE_FAILED',
      stream: true,
    });
    const failEventTypes = [];
    let failMessage = '';
    for await (const ev of failStream) {
      failEventTypes.push(ev.type);
      if (ev.type === 'response.failed') {
        failMessage = ev.response?.error?.message || '';
      }
    }
    assert.ok(failEventTypes.includes('response.failed'));
    assert.ok(!failEventTypes.includes('response.completed'));
    assert.equal(failMessage, 'deterministic sse failure');

    // 2g. Responses SSE mid-stream abort - must NOT forge response.completed
    const abortStream = await client.responses.create({
      model: 'gpt-5',
      input: 'RESP_ABORT_MIDSTREAM',
      stream: true,
    });
    const abortEvents = [];
    let abortThrew = false;
    try {
      for await (const ev of abortStream) {
        abortEvents.push(ev.type);
      }
    } catch {
      abortThrew = true;
    }
    assert.ok(!abortEvents.includes('response.completed'), 'Bridge forged response.completed on mid-stream abort!');
    assert.ok(abortEvents.includes('response.output_text.delta'));
    console.log(`PASS [OpenAI JS SDK Responses]: non-stream, incremental stream+unknown event, fn round-trip, background CRUD, 429 fidelity, SSE failure & abort (abortThrew=${abortThrew})`);

    // =========================================================================
    // 3. WebSocket: /v1/responses (ResponsesWS) and /v1/realtime (OpenAIRealtimeWS + OpenAIRealtimeWebSocket)
    // =========================================================================

    // 3a. /v1/responses via official ResponsesWS (server-side Authorization header)
    await new Promise((resolve, reject) => {
      const ws = new ResponsesWS(client);
      const received = [];
      ws.on('error', reject);
      ws.socket.on('open', () => {
        ws.send({ type: 'response.create', model: 'gpt-5', input: 'ping' });
      });
      ws.on('response.completed', (ev) => {
        received.push(ev);
        assert.equal(ev.response.output[0].content[0].text, 'ws-responses-ok');
        ws.close({ code: 1000, reason: 'done' });
      });
      ws.socket.on('close', (code) => {
        assert.equal(received.length, 1);
        assert.equal(code, 1000);
        resolve();
      });
    });
    assert.equal(upstream.seenWs.at(-1).url, '/v1/responses');
    assert.equal(upstream.seenWs.at(-1).receivedEvents[0].type, 'response.create');

    // 3b. /v1/realtime via official OpenAIRealtimeWS (server-side Authorization header)
    await new Promise((resolve, reject) => {
      const rt = new OpenAIRealtimeWS(
        {
          model: 'gpt-realtime',
          buildRealtimeURL: () => `ws://127.0.0.1:${bridgePort}/v1/realtime?model=gpt-realtime`,
        },
        client
      );
      let sawCreated = false;
      let sawUpdated = false;
      rt.on('error', reject);
      rt.on('session.created', () => {
        sawCreated = true;
        rt.send({ type: 'session.update', session: { instructions: 'server-header-mode' } });
      });
      rt.on('session.updated', (ev) => {
        sawUpdated = true;
        assert.equal(ev.session.instructions, 'server-header-mode');
        rt.close({ code: 1000, reason: 'done' });
      });
      rt.socket.on('close', (code) => {
        assert.ok(sawCreated && sawUpdated);
        assert.equal(code, 1000);
        resolve();
      });
    });
    assert.ok(upstream.seenWs.at(-1).url.startsWith('/v1/realtime?model=gpt-realtime'));

    // 3c. /v1/realtime via official OpenAIRealtimeWebSocket (native WebSocket Sec-WebSocket-Protocol auth)
    const orgClient = new OpenAI({
      apiKey: LOCAL_TOKEN,
      baseURL: `http://127.0.0.1:${bridgePort}/v1`,
      organization: 'org_demo_123',
      maxRetries: 0,
    });
    await new Promise((resolve, reject) => {
      const rt = new OpenAIRealtimeWebSocket(
        {
          model: 'gpt-realtime',
          buildRealtimeURL: () => `ws://127.0.0.1:${bridgePort}/v1/realtime?model=gpt-realtime`,
        },
        orgClient
      );
      let sawCreated = false;
      let sawUpdated = false;
      rt.on('error', reject);
      rt.on('session.created', () => {
        sawCreated = true;
        rt.send({ type: 'session.update', session: { instructions: 'native-subprotocol-mode' } });
      });
      rt.on('session.updated', (ev) => {
        sawUpdated = true;
        assert.equal(ev.session.instructions, 'native-subprotocol-mode');
        rt.close({ code: 1000, reason: 'done' });
      });
      rt.socket.addEventListener('close', (ev) => {
        assert.ok(sawCreated && sawUpdated);
        assert.equal(ev.code, 1000);
        resolve();
      });
    });
    const subprotoWs = upstream.seenWs.at(-1);
    assert.ok(subprotoWs.url.startsWith('/v1/realtime?model=gpt-realtime'));
    assert.equal(subprotoWs.headers['authorization'], `Bearer ${PROVIDER_KEY}`);
    assert.ok(subprotoWs.headers['sec-websocket-protocol'].includes('realtime'));
    assert.ok(subprotoWs.headers['sec-websocket-protocol'].includes('openai-organization.org_demo_123'));
    assert.ok(!subprotoWs.headers['sec-websocket-protocol'].includes(LOCAL_TOKEN));
    assert.ok(!subprotoWs.headers['sec-websocket-protocol'].includes('openai-insecure-api-key'));

    // 3d. Negative WebSocket subprotocol auth scoping checks
    const httpRealtimeSubproto = await fetch(`http://127.0.0.1:${bridgePort}/v1/realtime`, {
      headers: { 'Sec-WebSocket-Protocol': `realtime, openai-insecure-api-key.${LOCAL_TOKEN}` },
    });
    assert.equal(httpRealtimeSubproto.status, 401, 'Non-WS HTTP /v1/realtime must reject subprotocol auth');

    const responsesSubprotoStatus = await new Promise((resolve, reject) => {
      const req = http.request({
        host: '127.0.0.1',
        port: bridgePort,
        path: '/v1/responses',
        headers: {
          Upgrade: 'websocket',
          Connection: 'Upgrade',
          'Sec-WebSocket-Version': '13',
          'Sec-WebSocket-Key': crypto.randomBytes(16).toString('base64'),
          'Sec-WebSocket-Protocol': `realtime, openai-insecure-api-key.${LOCAL_TOKEN}`,
        },
      });
      req.on('response', (res) => {
        res.resume();
        resolve(res.statusCode);
      });
      req.on('upgrade', () => reject(new Error('/v1/responses unexpectedly accepted subprotocol auth!')));
      req.on('error', reject);
      req.end();
    });
    assert.equal(responsesSubprotoStatus, 401, '/v1/responses WS must reject subprotocol auth');
    console.log('PASS [WebSocket]: /v1/responses (ResponsesWS), /v1/realtime (OpenAIRealtimeWS + native OpenAIRealtimeWebSocket), scoping & stripping');

    // =========================================================================
    // 4. Claude Messages Protocol Fixture (/v1/messages & /v1/messages/count_tokens)
    // =========================================================================
    const claudeTools = [
      {
        name: 'lookup',
        description: 'Lookup value',
        input_schema: { type: 'object', properties: { q: { type: 'string' } }, required: ['q'] },
      },
    ];

    // 4a. Chat profile: non-streaming + streaming tool round-trip + count_tokens fallback
    await activateProfile(bridgePort, 'openai-chat.json');
    const chatCtRes = await fetch(`http://127.0.0.1:${bridgePort}/v1/messages/count_tokens`, {
      method: 'POST',
      headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        model: 'claude-sonnet-4-5',
        system: 'Be brief',
        tools: claudeTools,
        messages: [{ role: 'user', content: 'Count me' }],
      }),
    });
    assert.equal(chatCtRes.status, 200);
    assert.equal(chatCtRes.headers.get('x-claude-bridge-token-count'), 'estimated-fallback');

    // Chat non-streaming tool round-trip
    const cNs1 = await (
      await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
        method: 'POST',
        headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          model: 'claude-sonnet-4-5',
          max_tokens: 128,
          tools: claudeTools,
          messages: [{ role: 'user', content: 'CHAT_CLAUDE_NONSTREAM' }],
        }),
      })
    ).json();
    assert.equal(cNs1.stop_reason, 'tool_use');
    assert.equal(cNs1.content[0].id, 'call_ns_1');
    const cNs2 = await (
      await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
        method: 'POST',
        headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          model: 'claude-sonnet-4-5',
          max_tokens: 128,
          tools: claudeTools,
          messages: [
            { role: 'user', content: 'CHAT_CLAUDE_NONSTREAM' },
            { role: 'assistant', content: cNs1.content },
            { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'call_ns_1', content: 'blue' }] },
          ],
        }),
      })
    ).json();
    assert.equal(cNs2.stop_reason, 'end_turn');
    assert.ok(cNs2.content[0].text.includes('Tool result consumed'));

    // Chat streaming tool round-trip (with split UTF-8 + split tool JSON)
    const cSse1 = parseSseEvents(
      await (
        await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
          method: 'POST',
          headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model: 'claude-sonnet-4-5',
            max_tokens: 128,
            stream: true,
            tools: claudeTools,
            messages: [{ role: 'user', content: 'CHAT_CLAUDE_STREAM_TURN1' }],
          }),
        })
      ).text()
    );
    assert.equal(cSse1[0].event, 'message_start');
    assert.equal(cSse1.at(-1).event, 'message_stop');
    assert.equal(cSse1.at(-2).data.delta.stop_reason, 'tool_use');
    const cText1 = cSse1
      .filter((e) => e.event === 'content_block_delta' && e.data.delta.type === 'text_delta')
      .map((e) => e.data.delta.text)
      .join('');
    assert.equal(cText1, '你好');

    const cSse2 = parseSseEvents(
      await (
        await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
          method: 'POST',
          headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model: 'claude-sonnet-4-5',
            max_tokens: 128,
            stream: true,
            tools: claudeTools,
            messages: [
              { role: 'user', content: 'CHAT_CLAUDE_STREAM_TURN1' },
              { role: 'assistant', content: [{ type: 'tool_use', id: 'call_c1', name: 'lookup', input: { q: 'ok' } }] },
              { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'call_c1', content: 'done' }] },
            ],
          }),
        })
      ).text()
    );
    assert.equal(cSse2.at(-1).event, 'message_stop');
    assert.equal(cSse2.at(-2).data.delta.stop_reason, 'end_turn');

    // 4b. Responses profile: count_tokens native + non-streaming & streaming tool round-trips
    await activateProfile(bridgePort, 'openai-responses.json');
    const respCtRes = await fetch(`http://127.0.0.1:${bridgePort}/v1/messages/count_tokens`, {
      method: 'POST',
      headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        model: 'claude-sonnet-4-5',
        system: 'Be brief',
        tools: claudeTools,
        messages: [{ role: 'user', content: 'Count me' }],
      }),
    });
    assert.equal(respCtRes.status, 200);
    assert.equal(respCtRes.headers.get('x-claude-bridge-token-count'), 'openai-native');
    assert.deepEqual(await respCtRes.json(), { input_tokens: 246 });

    // Responses non-streaming tool round-trip
    const rNs1 = await (
      await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
        method: 'POST',
        headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          model: 'claude-sonnet-4-5',
          max_tokens: 128,
          tools: claudeTools,
          messages: [{ role: 'user', content: 'RESP_FN_ROUNDTRIP_TURN1' }],
        }),
      })
    ).json();
    assert.equal(rNs1.stop_reason, 'tool_use');
    assert.equal(rNs1.content[0].id, 'call_rt_999');

    const rNs2 = await (
      await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
        method: 'POST',
        headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
        body: JSON.stringify({
          model: 'claude-sonnet-4-5',
          max_tokens: 128,
          tools: claudeTools,
          messages: [
            { role: 'user', content: 'RESP_FN_ROUNDTRIP_TURN1' },
            { role: 'assistant', content: rNs1.content },
            { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'call_rt_999', content: '99' }] },
          ],
        }),
      })
    ).json();
    assert.equal(rNs2.stop_reason, 'end_turn');
    assert.equal(rNs2.content[0].text, '{"sku":"A1","price":99}');

    // Responses streaming tool round-trip (with split UTF-8 + tool_result round-trip)
    const rSse1 = parseSseEvents(
      await (
        await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
          method: 'POST',
          headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model: 'claude-sonnet-4-5',
            max_tokens: 128,
            stream: true,
            tools: claudeTools,
            messages: [{ role: 'user', content: 'RESP_CLAUDE_STREAM_TURN1' }],
          }),
        })
      ).text()
    );
    assert.equal(rSse1[0].event, 'message_start');
    assert.equal(rSse1.at(-1).event, 'message_stop');
    assert.equal(rSse1.at(-2).data.delta.stop_reason, 'tool_use');
    const rText1 = rSse1
      .filter((e) => e.event === 'content_block_delta' && e.data.delta.type === 'text_delta')
      .map((e) => e.data.delta.text)
      .join('');
    assert.equal(rText1, '桥梁');

    const rSse2 = parseSseEvents(
      await (
        await fetch(`http://127.0.0.1:${bridgePort}/v1/messages`, {
          method: 'POST',
          headers: { 'x-api-key': LOCAL_TOKEN, 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model: 'claude-sonnet-4-5',
            max_tokens: 128,
            stream: true,
            tools: claudeTools,
            messages: [
              { role: 'user', content: 'RESP_CLAUDE_STREAM_TURN1' },
              { role: 'assistant', content: [{ type: 'tool_use', id: 'call_rs_1', name: 'lookup', input: { q: 'ok' } }] },
              { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'call_rs_1', content: 'done' }] },
            ],
          }),
        })
      ).text()
    );
    assert.equal(rSse2.at(-1).event, 'message_stop');
    assert.equal(rSse2.at(-2).data.delta.stop_reason, 'end_turn');
    console.log('PASS [Claude Messages -> OpenAI]: Chat & Responses non-stream + stream tool round-trips, count_tokens native vs fallback');

    if (process.env.CLAUDE_CODE_EXE) {
      await testClaudeCode(process.env.CLAUDE_CODE_EXE, bridgePort, upstream, tempDir);
    }

    // Verify local token NEVER appeared in bridge logs!
    assert.ok(
      !bridgeLogs.includes(LOCAL_TOKEN),
      'Local auth token appeared in bridge logs!'
    );

    // Graceful shutdown
    const shutRes = await fetch(`http://127.0.0.1:${bridgePort}/admin/shutdown`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${LOCAL_TOKEN}` },
    });
    assert.equal(shutRes.status, 200);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Bridge did not exit on shutdown')), 8000);
      proc.once('exit', (code) => {
        clearTimeout(timer);
        assert.equal(code, 0);
        resolve();
      });
    });
    console.log('ALL E2E CHECKS PASSED');
  } finally {
    if (proc.exitCode === null) {
      proc.kill();
    }
    await upstream.close();
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error('E2E FAILED:', err);
  process.exit(1);
});
