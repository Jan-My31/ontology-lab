import * as UI from '@objectstack/spec/ui';

/**
 * Order Lab Person Views
 */
const orderLabPersonViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_person',
  list: {
    label: 'All People',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'note' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default orderLabPersonViews;
