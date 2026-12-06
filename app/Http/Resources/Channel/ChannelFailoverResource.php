<?php

namespace App\Http\Resources\Channel;

use App\Models\Channel;
use Dedoc\Scramble\Attributes\SchemaName;
use Illuminate\Database\Eloquent\Relations\HasManyThrough;
use Illuminate\Http\Request;
use Illuminate\Http\Resources\Json\JsonResource;

/**
 * A failover channel attached to a primary channel, loaded through the
 * `failoverChannels` relation constrained with withPriority().
 *
 * @mixin Channel
 */
#[SchemaName('ChannelFailover')]
class ChannelFailoverResource extends JsonResource
{
    /**
     * Transform the resource into an array.
     */
    public function toArray(Request $request): array
    {
        return [
            'id' => $this->id,
            /** @var string|null */
            'title' => $this->title_custom ?? $this->title,
            /**
             * Failover order, lowest first.
             *
             * @var int
             */
            'priority' => (int) ($this->failover_priority ?? 0),
        ];
    }

    /**
     * Eager-load constraint that selects each failover's sort order. The relation runs
     * through channel_failovers rather than a pivot, so the sort isn't loaded otherwise.
     * The relation stops adding `channels.*` once a select is set, so it is named here.
     */
    public static function withPriority(HasManyThrough $query): void
    {
        $query->addSelect(['channels.*', 'channel_failovers.sort as failover_priority']);
    }
}
