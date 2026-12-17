import { createBoardService } from './service.js'

export const inject = ['connection']

export function apply(ctx, config) {
  const service = createBoardService(config)
  ctx.effect(() => () => service.dispose())
  // The DSH connection owns authentication, routing and route teardown.
  ctx.connection.fetch.register({
    path: '/api/rs-board.read',
    methods: ['GET'],
    requestBody: 'buffered',
    async fetch(request) {
      const query = Object.fromEntries(new URL(request.url).searchParams)
      const headers = { 'cache-control': 'no-store' }
      try {
        return Response.json(await service.read(query), { headers })
      } catch (error) {
        return Response.json({ error: error.message }, { status: 502, headers })
      }
    },
  })
}
