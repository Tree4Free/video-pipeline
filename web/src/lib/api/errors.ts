import type { Problem } from './types';

export class ApiError extends Error {
  readonly status: number;
  readonly problem: Problem;

  constructor(status: number, problem: Problem) {
    super(problem.detail ?? problem.title);
    this.name = 'ApiError';
    this.status = status;
    this.problem = problem;
  }

  static fromResponse(response: Response, body: unknown): ApiError {
    const p = body as Partial<Problem> | undefined;
    const problem: Problem =
      p && typeof p === 'object' && typeof p.title === 'string'
        ? {
            ...p,
            type: p.type ?? 'about:blank',
            title: p.title,
            status: p.status ?? response.status
          }
        : {
            type: 'about:blank',
            title: response.statusText || `HTTP ${response.status}`,
            status: response.status
          };
    return new ApiError(response.status, problem);
  }
}
